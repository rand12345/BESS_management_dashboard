//! TOML config loader — implements the `ConfigRepo` port. Flat `[[site]]` /
//! `[[inverter]]` tables (easy to author) are assembled into nested domain
//! `Site`s; `[models.*]` tables become the decoding maps.
use super::registry::EnergyProviderFactory;
use crate::domain::{
    AlertRule, AlertThresholds, Battery, DataSource, EnergyProviderConfig, Inverter, Peripheral, PeripheralKind, Site,
    SiteMeta, VppSettings,
};
use crate::ports::{
    AppConfig, AuthSettings, CfAccessCfg, LegacyAdmin, ConfigRepo, ConfigStore, HistoryCfg, ModelMap, NarrativeCfg, NotifyCfg, OllamaCfg, ServerCfg,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub struct TomlConfig {
    pub path: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Raw {
    #[serde(default)]
    server: ServerCfg,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth: Option<AuthSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tailnet: Option<LegacyAdmin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cf_access: Option<CfAccessCfg>,
    #[serde(default)]
    history: Option<HistoryCfg>,
    #[serde(default)]
    alerts: Option<AlertThresholds>,
    #[serde(default)]
    notify: Option<NotifyCfg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ollama: Option<OllamaCfg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    narrative: Option<NarrativeCfg>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    site: Vec<SiteRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inverter: Vec<InvRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    battery: Vec<BatteryRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    peripheral: Vec<PeripheralRow>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    models: BTreeMap<String, ModelMap>,
}

#[derive(Serialize, Deserialize)]
struct SiteRow {
    id: String,
    name: String,
    #[serde(default)]
    meta: SiteMeta,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    alert_rules: Vec<AlertRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vpp: Option<VppSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    octopus: Option<crate::domain::OctopusSiteCfg>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    energy_provider: Vec<toml::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tariff: Option<crate::domain::cost::TariffConfig>,
}

#[derive(Serialize, Deserialize)]
struct InvRow {
    /// Owning site id. Omitted = an **orphaned** inverter (no site assignment);
    /// it lands in `AppConfig.orphans` instead of a `Site`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    site: Option<String>,
    id: String,
    name: String,
    manufacturer: String,
    model: String,
    /// Optional for backwards-compatible loading; source-less entries are not
    /// surfaced or polled by the live dashboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<DataSource>,
}

/// Flat battery row, foreign-keyed to its parent inverter by (`site`,
/// `inverter`). Assembled into `Inverter.batteries` on load. A `site` of `None`
/// means the parent inverter is orphaned (looked up in `AppConfig.orphans`).
#[derive(Serialize, Deserialize)]
struct BatteryRow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    site: Option<String>,
    inverter: String,
    id: String,
    name: String,
    manufacturer: String,
    model: String,
    source: DataSource,
}

/// Flat site-peripheral row (meter / datalogger), foreign-keyed to its site.
/// Assembled into `Site.peripherals` on load.
#[derive(Serialize, Deserialize)]
struct PeripheralRow {
    site: String,
    id: String,
    name: String,
    manufacturer: String,
    model: String,
    kind: PeripheralKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<DataSource>,
}

impl ConfigRepo for TomlConfig {
    fn load(&self) -> anyhow::Result<AppConfig> {
        Self::parse(&std::fs::read_to_string(&self.path)?)
    }
}

impl TomlConfig {
    pub fn parse(contents: &str) -> anyhow::Result<AppConfig> {
        let raw: Raw = toml::from_str(contents)
            .map_err(|error| anyhow::anyhow!("Invalid TOML configuration: {}", error.message()))?;
        let narrative = if let Some(legacy) = raw.ollama {
            tracing::warn!("[ollama] is deprecated. Use [narrative] with provider = \"ollama\".");
            raw.narrative.or_else(|| Some(legacy.into()))
        } else {
            raw.narrative
        };
        if let Some(settings) = &narrative {
            super::registry::NarratorFactory::validate(settings)?;
        }
        if let Some(notify) = &raw.notify {
            notify.validate().map_err(anyhow::Error::msg)?;
        }
        for site in &raw.site {
            if let Some(tariff) = &site.tariff { tariff.validate().map_err(anyhow::Error::msg)?; }
            if let Some(octopus) = &site.octopus {
                octopus.validate().map_err(anyhow::Error::msg)?;
            }
        }
        let mut sites: Vec<Site> = raw.site.into_iter().map(|mut row| {
            anyhow::ensure!(
                row.energy_provider.len() + usize::from(row.octopus.is_some()) <= 1,
                "site {:?} supports only one energy provider (including [site.octopus])",
                row.id
            );
            let mut energy_provider = None;
            if let Some(value) = row.energy_provider.pop() {
                let config: EnergyProviderConfig = value.clone().try_into()?;
                if config.kind == "octopus" {
                    let mut octopus: crate::domain::OctopusSiteCfg = value.try_into()?;
                    octopus.validate().map_err(anyhow::Error::msg)?;
                    octopus.declared_as_provider = true;
                    row.octopus = Some(octopus);
                } else {
                    EnergyProviderFactory::validate(&config)?;
                    energy_provider = Some(config);
                }
            }
            Ok(Site {
                id: row.id,
                name: row.name,
                inverters: vec![],
                meta: row.meta,
                alert_rules: row.alert_rules,
                peripherals: vec![],
                vpp: row.vpp,
                octopus: row.octopus,
                energy_provider,
                tariff: row.tariff,
            })
        }).collect::<anyhow::Result<_>>()?;
        // An inverter with `site = None` is orphaned (no site assignment) and
        // collects in a separate pool; otherwise it attaches to its site.
        let mut orphans: Vec<Inverter> = vec![];
        for r in raw.inverter {
            let inv = Inverter {
                id: r.id,
                name: r.name,
                manufacturer: r.manufacturer,
                model: r.model,
                source: r.source,
                batteries: vec![],
            };
            match &r.site {
                Some(site) => match sites.iter_mut().find(|s| s.id == *site) {
                    Some(s) => s.inverters.push(inv),
                    None => anyhow::bail!("inverter {} references unknown site {}", inv.id, site),
                },
                None => orphans.push(inv),
            }
        }
        // Batteries attach to a parent inverter (a Battery can never sit on a
        // Site without one). A battery with `site = Some` resolves in that site;
        // `site = None` resolves against the orphan pool. Bail on a dangling ref.
        for r in raw.battery {
            let batt = Battery {
                id: r.id,
                name: r.name,
                manufacturer: r.manufacturer,
                model: r.model,
                source: r.source,
            };
            let parents: &mut Vec<Inverter> = match &r.site {
                Some(site) => {
                    &mut sites
                        .iter_mut()
                        .find(|s| s.id == *site)
                        .ok_or_else(|| {
                            anyhow::anyhow!("battery {} references unknown site {}", batt.id, site)
                        })?
                        .inverters
                }
                None => &mut orphans,
            };
            match parents.iter_mut().find(|i| i.id == r.inverter) {
                Some(inv) => inv.batteries.push(batt),
                None => anyhow::bail!(
                    "battery {} references unknown inverter {}{}",
                    batt.id,
                    r.inverter,
                    match &r.site {
                        Some(s) => format!(" in site {s}"),
                        None => " in orphan pool".to_string(),
                    }
                ),
            }
        }
        // Peripherals (meters / dataloggers) attach at site level.
        for r in raw.peripheral {
            let p = Peripheral {
                id: r.id,
                name: r.name,
                manufacturer: r.manufacturer,
                model: r.model,
                kind: r.kind,
                source: r.source,
            };
            match sites.iter_mut().find(|s| s.id == r.site) {
                Some(s) => s.peripherals.push(p),
                None => anyhow::bail!("peripheral {} references unknown site {}", p.id, r.site),
            }
        }
        let config = AppConfig {
            auth: raw.auth,
            tailnet: raw.tailnet,
            cf_access: raw.cf_access,
            server: raw.server,
            history: raw.history,
            alerts: raw.alerts,
            notify: raw.notify,
            narrative,
            sites,
            orphans,
            models: raw.models,
        };
        super::registry::TelemetrySourceFactory::validate_plugins(&config)?;
        Ok(config)
    }
}

impl ConfigStore for TomlConfig {
    fn config_path(&self) -> Option<PathBuf> { Some(self.path.clone()) }
    /// Serialize the in-memory config back to the flat on-disk TOML shape and
    /// write it atomically (temp file in the same dir, then rename). The nested
    /// `AppConfig` is flattened into `[[site]]` / `[[inverter]]` rows so the
    /// file stays in the same author-friendly format `load()` expects.
    fn save(&self, cfg: &AppConfig) -> anyhow::Result<()> {
        super::registry::TelemetrySourceFactory::validate_plugins(cfg)?;
        if let Some(settings) = &cfg.narrative {
            super::registry::NarratorFactory::validate(settings)?;
        }
        if let Some(notify) = &cfg.notify {
            notify.validate().map_err(anyhow::Error::msg)?;
        }
        let site_rows = cfg.sites.iter().map(|site| {
            if let Some(tariff) = &site.tariff {
                tariff.validate().map_err(anyhow::Error::msg)?;
            }
            let mut octopus = site.octopus.clone();
            let mut energy_provider = Vec::new();
            if let Some(config) = &site.energy_provider {
                anyhow::ensure!(octopus.is_none(), "site {:?} supports only one energy provider", site.id);
                EnergyProviderFactory::validate(config)?;
                energy_provider.push(toml::Value::try_from(config)?);
            }
            if let Some(config) = &octopus {
                config.validate().map_err(anyhow::Error::msg)?;
                if config.declared_as_provider {
                    let mut table = toml::Table::try_from(config)?;
                    table.insert("type".into(), "octopus".into());
                    energy_provider.push(toml::Value::Table(table));
                    octopus = None;
                }
            }
            Ok(SiteRow {
                id: site.id.clone(),
                name: site.name.clone(),
                meta: site.meta.clone(),
                alert_rules: site.alert_rules.clone(),
                vpp: site.vpp.clone(),
                octopus,
                energy_provider,
                tariff: site.tariff.clone(),
            })
        }).collect::<anyhow::Result<_>>()?;
        let raw = Raw {
            auth: cfg.auth.clone(),
            tailnet: cfg.tailnet.clone(),
            cf_access: cfg.cf_access.clone(),
            server: cfg.server.clone(),
            history: cfg.history.clone(),
            alerts: cfg.alerts.clone(),
            notify: cfg.notify.clone(),
            ollama: None,
            narrative: cfg.narrative.clone(),
            site: site_rows,
            inverter: cfg
                .sites
                .iter()
                .flat_map(|s| {
                    s.inverters.iter().map(move |inv| InvRow {
                        site: Some(s.id.clone()),
                        id: inv.id.clone(),
                        name: inv.name.clone(),
                        manufacturer: inv.manufacturer.clone(),
                        model: inv.model.clone(),
                        source: inv.source.clone(),
                    })
                })
                .chain(cfg.orphans.iter().map(|inv| InvRow {
                    site: None,
                    id: inv.id.clone(),
                    name: inv.name.clone(),
                    manufacturer: inv.manufacturer.clone(),
                    model: inv.model.clone(),
                    source: inv.source.clone(),
                }))
                .collect(),
            battery: cfg
                .sites
                .iter()
                .flat_map(|s| {
                    s.inverters.iter().flat_map(move |inv| {
                        inv.batteries.iter().map(move |b| BatteryRow {
                            site: Some(s.id.clone()),
                            inverter: inv.id.clone(),
                            id: b.id.clone(),
                            name: b.name.clone(),
                            manufacturer: b.manufacturer.clone(),
                            model: b.model.clone(),
                            source: b.source.clone(),
                        })
                    })
                })
                .chain(cfg.orphans.iter().flat_map(|inv| {
                    inv.batteries.iter().map(move |b| BatteryRow {
                        site: None,
                        inverter: inv.id.clone(),
                        id: b.id.clone(),
                        name: b.name.clone(),
                        manufacturer: b.manufacturer.clone(),
                        model: b.model.clone(),
                        source: b.source.clone(),
                    })
                }))
                .collect(),
            peripheral: cfg
                .sites
                .iter()
                .flat_map(|s| {
                    s.peripherals.iter().map(move |p| PeripheralRow {
                        site: s.id.clone(),
                        id: p.id.clone(),
                        name: p.name.clone(),
                        manufacturer: p.manufacturer.clone(),
                        model: p.model.clone(),
                        kind: p.kind,
                        source: p.source.clone(),
                    })
                })
                .collect(),
            models: cfg.models.clone(),
        };
        let text = toml::to_string_pretty(&raw)?;
        let parent = self.path.parent().filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        #[cfg(unix)]
        let directory = std::fs::File::open(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        match self.path.metadata() {
            Ok(metadata) => temporary.as_file().set_permissions(metadata.permissions())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        temporary.write_all(text.as_bytes())?;
        temporary.as_file().sync_all()?;
        temporary.persist(&self.path)?;
        // Rename is the commit point. A later directory sync failure cannot
        // be returned as a failed save because the new config is already visible.
        #[cfg(unix)]
        if let Err(error) = directory.sync_all() {
            tracing::warn!(%error, "Config was replaced but directory sync failed");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::ConfigRepo;

    #[test]
    fn legacy_ollama_is_migrated_and_narrative_takes_precedence() {
        let legacy = "[ollama]\nurl = 'http://127.0.0.1:11434'\nmodel = 'legacy'";
        let config = TomlConfig::parse(legacy).unwrap();
        let settings = config.narrative.as_ref().unwrap();
        assert!(settings.enabled);
        assert_eq!(settings.provider, "ollama");
        assert_eq!(settings.model.as_deref(), Some("legacy"));
        assert_eq!((settings.timeout_secs, settings.max_tokens), (45, 220));

        let tmp = tempfile::tempdir().unwrap();
        let store = TomlConfig { path: tmp.path().join("config.toml") };
        store.save(&config).unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(saved.contains("[narrative]"));
        assert!(!saved.contains("[ollama]"));

        let both = format!("{legacy}\n[narrative]\nprovider = 'anthropic'");
        let settings = TomlConfig::parse(&both).unwrap().narrative.unwrap();
        assert!(!settings.enabled);
        assert_eq!(settings.provider, "anthropic");
        assert_eq!((settings.timeout_secs, settings.max_tokens), (60, 800));
    }

    #[test]
    fn narrative_debug_redacts_keys_and_loader_rejects_literals() {
        let config = TomlConfig::parse("[narrative]\napi_key = '${BESS_NARRATIVE_EXAMPLE}'").unwrap();
        let mut settings = config.narrative.unwrap();
        assert!(!format!("{settings:?}").contains("BESS_NARRATIVE_EXAMPLE"));
        settings.api_key = Some("synthetic-private-value".into());
        let debug = format!("{settings:?}");
        assert!(debug.contains("***"));
        assert!(!debug.contains("synthetic-private-value"));
        let error = TomlConfig::parse("[narrative]\napi_key = 'synthetic-private-value'").unwrap_err();
        assert!(error.to_string().contains("environment reference"));
        assert!(!error.to_string().contains("synthetic-private-value"));
    }

    /// A config with no `[history]` table must still save: TOML has no null, so
    /// the `None` branch must be exercised, not assumed.
    #[test]
    fn saves_without_history_table() {
        let src = TomlConfig {
            path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/sim/sites.toml.fixture"),
        };
        let mut cfg = src.load().expect("load fixture config");
        assert_eq!(cfg.alert_thresholds(), AlertThresholds::default());
        cfg.history = None;

        let tmp = std::env::temp_dir().join(format!("sites-nh-{}.toml", std::process::id()));
        let store = TomlConfig { path: tmp.clone() };
        store.save(&cfg).expect("save with history = None");
        assert!(store.load().expect("reload").history.is_none());
        let _ = std::fs::remove_file(tmp);
    }

    #[test]
    fn octopus_settings_are_per_site_and_redacted_key_round_trips_safely() {
        let toml = r#"
[server]
ws_addr = "127.0.0.1:0"

[[site]]
id = "home"
name = "Home"
[site.octopus]
api_key = "${OCTOPUS_API_HOME}"
account_number = "A-HOME"
supply_point = "1111111111111"
auto_join = true
charge_power_w = 5000.0
target_soc_pct = 90.0
[site.octopus.actions]
free_electricity = "force_charge"
saving_session_turn_down = "no_action"
saving_session_turn_up = "force_charge"
weekend_happy_hour = "no_action"

[[site]]
id = "workshop"
name = "Workshop"
[site.octopus]
api_key = "${OCTOPUS_API_WORKSHOP}"
account_number = "A-WORKSHOP"
supply_point = "2222222222222"
dry_run = false
timezone = "Europe/London"
"#;
        let source_path =
            std::env::temp_dir().join(format!("sites-octopus-src-{}.toml", std::process::id()));
        std::fs::write(&source_path, toml).unwrap();
        let source = TomlConfig {
            path: source_path.clone(),
        };
        let mut cfg = source.load().expect("load Octopus config");
        assert_eq!(
            cfg.sites[0].octopus.as_ref().unwrap().account_number,
            "A-HOME"
        );
        assert_eq!(
            cfg.sites[1].octopus.as_ref().unwrap().account_number,
            "A-WORKSHOP"
        );
        // Each site carries its own API-key env reference.
        assert_eq!(
            cfg.sites[0].octopus.as_ref().unwrap().api_key,
            "${OCTOPUS_API_HOME}"
        );
        assert_eq!(
            cfg.sites[1].octopus.as_ref().unwrap().api_key,
            "${OCTOPUS_API_WORKSHOP}"
        );
        assert!(cfg.sites[0].octopus.as_ref().unwrap().dry_run);
        assert!(!cfg.sites[1].octopus.as_ref().unwrap().dry_run);
        assert!(!cfg.sites[1].octopus.as_ref().unwrap().auto_join);
        assert_eq!(
            cfg.sites[1].octopus.as_ref().unwrap().free_import_cap_kwh,
            Some(16.0)
        );
        assert_eq!(
            cfg.sites[1]
                .octopus
                .as_ref()
                .unwrap()
                .actions
                .weekend_happy_hour,
            crate::domain::FlexAction::ForceCharge
        );
        // Operation names default per site when unspecified.
        assert_eq!(
            cfg.sites[1]
                .octopus
                .as_ref()
                .unwrap()
                .book_saving_sessions_weekend_happy_hour_event_operation,
            "bookSavingSessionsWeekendHappyHourEvent"
        );

        // A redacted per-site key must restore the stored env reference on save.
        for site in cfg.sites.iter_mut() {
            if let Some(octopus) = site.octopus.as_mut() {
                let current = octopus.clone();
                let mut incoming = current.redact();
                incoming.keep_api_key_if_redacted(&current);
                *octopus = incoming;
            }
        }

        let saved_path =
            std::env::temp_dir().join(format!("sites-octopus-rt-{}.toml", std::process::id()));
        let store = TomlConfig {
            path: saved_path.clone(),
        };
        store.save(&cfg).expect("save redacted update");
        let back = store.load().expect("reload redacted update");
        assert_eq!(
            back.sites[0].octopus.as_ref().unwrap().api_key,
            "${OCTOPUS_API_HOME}",
            "the redaction sentinel must never replace the stored environment reference"
        );
        assert_eq!(
            back.sites[1].octopus.as_ref().unwrap().api_key,
            "${OCTOPUS_API_WORKSHOP}"
        );
        assert_eq!(
            back.sites[0].octopus.as_ref().unwrap().supply_point,
            "1111111111111"
        );
        assert_eq!(
            back.sites[1].octopus.as_ref().unwrap().supply_point,
            "2222222222222"
        );
        let _ = std::fs::remove_file(source_path);
        let _ = std::fs::remove_file(saved_path);
    }

    #[test]
    fn plaintext_octopus_api_key_is_rejected() {
        let toml = r#"
[server]
ws_addr = "127.0.0.1:0"

[[site]]
id = "home"
name = "Home"
[site.octopus]
api_key = "plaintext-not-allowed"
account_number = "A-HOME"
supply_point = "1111111111111"
"#;
        let path =
            std::env::temp_dir().join(format!("sites-octopus-plain-{}.toml", std::process::id()));
        std::fs::write(&path, toml).unwrap();
        let error = TomlConfig { path: path.clone() }
            .load()
            .expect_err("plaintext API key must not enter AppConfig");
        assert!(error.to_string().contains("environment reference"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn invalid_happy_hour_booking_operation_is_rejected() {
        let toml = r#"
[server]
ws_addr = "127.0.0.1:0"

[[site]]
id = "home"
name = "Home"
[site.octopus]
api_key = "${OCTOPUS_API_KEY}"
account_number = "A-HOME"
supply_point = "1111111111111"
book_saving_sessions_weekend_happy_hour_event_operation = "bookEvent { injected }"
"#;
        let path = std::env::temp_dir().join(format!(
            "sites-octopus-bad-book-operation-{}.toml",
            std::process::id()
        ));
        std::fs::write(&path, toml).unwrap();
        let error = TomlConfig { path: path.clone() }
            .load()
            .expect_err("booking operation must reject GraphQL injection syntax");
        assert!(error.to_string().contains("GraphQL identifier"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn absent_octopus_table_disables_the_integration() {
        let toml = r#"
[server]
ws_addr = "127.0.0.1:0"

[[site]]
id = "home"
name = "Home"
"#;
        let path =
            std::env::temp_dir().join(format!("sites-no-octopus-{}.toml", std::process::id()));
        std::fs::write(&path, toml).unwrap();
        let cfg = TomlConfig { path: path.clone() }
            .load()
            .expect("load without Octopus");
        assert!(cfg.sites[0].octopus.is_none());
        let _ = std::fs::remove_file(path);
    }

    /// load fixture config → save to a temp path → reload → counts & key fields match.
    #[test]
    fn round_trips_through_toml() {
        let src = TomlConfig {
            path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/sim/sites.toml.fixture"),
        };
        let mut cfg = src.load().expect("load fixture config");
        cfg.history = Some(HistoryCfg {
            url: Some("http://127.0.0.1:8086".into()),
            db: Some("solar".into()),
            enabled: Some(true),
            ..Default::default()
        });
        cfg.alerts = Some(AlertThresholds {
            cell_over_voltage_mv: 4_150.0,
            stale_after_ms: 180_000,
            ..AlertThresholds::default()
        });

        let tmp = std::env::temp_dir().join(format!("sites-rt-{}.toml", std::process::id()));
        let store = TomlConfig { path: tmp.clone() };
        store.save(&cfg).expect("save");

        let back = store.load().expect("reload");
        let history = back.history.as_ref().expect("history config");
        assert_eq!(history.url.as_deref(), Some("http://127.0.0.1:8086"));
        assert_eq!(history.db.as_deref(), Some("solar"));
        assert_eq!(history.enabled, Some(true));
        let alerts = back.alerts.as_ref().expect("alert thresholds");
        assert_eq!(alerts.cell_over_voltage_mv, 4_150.0);
        assert_eq!(alerts.stale_after_ms, 180_000);
        assert_eq!(back.sites.len(), cfg.sites.len(), "site count");
        assert_eq!(back.orphans.len(), cfg.orphans.len(), "orphan count");
        assert_eq!(back.models.len(), cfg.models.len(), "model count");
        for (a, b) in cfg.sites.iter().zip(&back.sites) {
            assert_eq!(a.id, b.id);
            assert_eq!(
                a.inverters.len(),
                b.inverters.len(),
                "inverter count for {}",
                a.id
            );
            assert_eq!(a.meta.system_size_kwp, b.meta.system_size_kwp);
            for (ia, ib) in a.inverters.iter().zip(&b.inverters) {
                assert_eq!(ia.id, ib.id);
                assert_eq!(
                    ia.batteries.len(),
                    ib.batteries.len(),
                    "battery count for {}::{}",
                    a.id,
                    ia.id
                );
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    /// A battery nested under an inverter survives the flat round-trip and lands
    /// back under the same parent inverter.
    #[test]
    fn battery_round_trips_under_parent_inverter() {
        use crate::domain::{Battery, DataSource, Inverter, Site};
        let cfg = AppConfig {
            auth: None,
            tailnet: None,
            cf_access: None,
            server: ServerCfg {
                ws_addr: "127.0.0.1:0".into(),
                poll_ms: 1000, ui_dir: None,
            },
            history: None,
            alerts: None,
            notify: None,
            narrative: None,
            sites: vec![Site {
                id: "s1".into(),
                name: "Site 1".into(),
                meta: Default::default(),
                alert_rules: vec![],
                peripherals: vec![],
                vpp: None,
                octopus: None, energy_provider: None, tariff: None,
                inverters: vec![Inverter {
                    id: "gen-inv".into(),
                    name: "Generic Inverter".into(),
                    manufacturer: "Generic".into(),
                    model: "Generic".into(),
                    source: None, // placeholder: parents the battery, no source
                    batteries: vec![Battery {
                        id: "pack-a".into(),
                        name: "Pack A".into(),
                        manufacturer: "Dala".into(),
                        model: "Battery Emulator".into(),
                        source: DataSource::Mqtt {
                            host: "192.0.2.1".into(),
                            port: 1883,
                            base_topic: "bms/x".into(),
                            map: "dala_battery_emulator".into(),
                            stale_after_secs: std::num::NonZeroU64::new(45),
                            username: Some("${MQTT_USER}".into()),
                            password: Some("${MQTT_PASSWORD}".into()),
                        },
                    }],
                }],
            }],
            orphans: vec![],
            models: BTreeMap::new(),
        };

        let tmp = std::env::temp_dir().join(format!("sites-batt-{}.toml", std::process::id()));
        let store = TomlConfig { path: tmp.clone() };
        store.save(&cfg).expect("save");
        let back = store.load().expect("reload");

        let inv = &back.sites[0].inverters[0];
        assert!(inv.source.is_none(), "generic inverter keeps no source");
        assert_eq!(inv.batteries.len(), 1, "battery survives round-trip");
        assert_eq!(inv.batteries[0].id, "pack-a");
        let _ = std::fs::remove_file(&tmp);
    }

    /// An orphaned inverter (no `site`) and an orphaned battery under it survive
    /// the flat round-trip and land back in the `orphans` pool, not in any site.
    #[test]
    fn orphan_inverter_and_battery_round_trip() {
        let toml = r#"
[server]
ws_addr = "127.0.0.1:0"
poll_ms = 1000

[[site]]
id = "s1"
name = "Site 1"

[[inverter]]
id = "lonely-inv"
name = "Unassigned Inverter"
manufacturer = "Generic"
model = "Generic"

[[battery]]
inverter = "lonely-inv"
id = "lonely-pack"
name = "Unassigned Pack"
manufacturer = "Dala"
model = "Battery Emulator"
[battery.source]
type = "mqtt"
host = "192.0.2.1"
port = 1883
base_topic = "bms/x"
map = "dala_battery_emulator"
"#;
        let load_tmp = std::env::temp_dir().join(format!("sites-orph-{}.toml", std::process::id()));
        std::fs::write(&load_tmp, toml).unwrap();
        let cfg = (TomlConfig {
            path: load_tmp.clone(),
        })
        .load()
        .expect("load");
        assert!(
            cfg.sites[0].inverters.is_empty(),
            "orphan stays out of the site"
        );
        assert_eq!(cfg.orphans.len(), 1, "one orphaned inverter");
        assert_eq!(cfg.orphans[0].id, "lonely-inv");
        assert_eq!(
            cfg.orphans[0].batteries.len(),
            1,
            "orphan keeps its battery"
        );

        // save → reload preserves the orphan pool
        let rt_tmp =
            std::env::temp_dir().join(format!("sites-orph-rt-{}.toml", std::process::id()));
        let store = TomlConfig {
            path: rt_tmp.clone(),
        };
        store.save(&cfg).expect("save");
        let back = store.load().expect("reload");
        assert_eq!(back.orphans.len(), 1, "orphan survives round-trip");
        assert_eq!(back.orphans[0].batteries[0].id, "lonely-pack");
        assert!(back.sites[0].inverters.is_empty());
        let _ = std::fs::remove_file(&load_tmp);
        let _ = std::fs::remove_file(&rt_tmp);
    }

    /// A meter + datalogger attached to a site survive the flat round-trip and
    /// land back under the same site with their kinds intact.
    #[test]
    fn peripherals_round_trip_under_site() {
        let toml = r#"
[server]
ws_addr = "127.0.0.1:0"
poll_ms = 1000

[[site]]
id = "s1"
name = "Site 1"

[[peripheral]]
site = "s1"
id = "mtr-1"
name = "Grid Meter"
manufacturer = "Acme"
model = "EM-100"
kind = "meter"

[[peripheral]]
site = "s1"
id = "log-1"
name = "Logger"
manufacturer = "Acme"
model = "DL-1"
kind = "datalogger"
"#;
        let load_tmp =
            std::env::temp_dir().join(format!("sites-perif-{}.toml", std::process::id()));
        std::fs::write(&load_tmp, toml).unwrap();
        let cfg = (TomlConfig {
            path: load_tmp.clone(),
        })
        .load()
        .expect("load");
        assert_eq!(cfg.sites[0].peripherals.len(), 2, "both peripherals load");
        assert_eq!(cfg.sites[0].peripherals[0].kind, PeripheralKind::Meter);
        assert_eq!(cfg.sites[0].peripherals[1].kind, PeripheralKind::Datalogger);

        let rt_tmp =
            std::env::temp_dir().join(format!("sites-perif-rt-{}.toml", std::process::id()));
        let store = TomlConfig {
            path: rt_tmp.clone(),
        };
        store.save(&cfg).expect("save");
        let back = store.load().expect("reload");
        assert_eq!(
            back.sites[0].peripherals.len(),
            2,
            "peripherals survive round-trip"
        );
        assert_eq!(back.sites[0].peripherals[1].id, "log-1");
        let _ = std::fs::remove_file(&load_tmp);
        let _ = std::fs::remove_file(&rt_tmp);
    }

    /// A site's FoxESS/Axle mapping and policy survives the flat TOML
    /// round-trip. This keeps VPP configuration additive for existing sites.
    #[test]
    fn vpp_settings_round_trip_under_site() {
        let toml = r#"
[server]
ws_addr = "127.0.0.1:0"
poll_ms = 1000

[[site]]
id = "s1"
name = "Site 1"

[site.vpp]
foxess_device_sn = "FOX-123"
foxess_api_key = "${FOXESS_API_KEY_S1}"
axle_api_key = "${AXLE_API_KEY_S1}"
charge_power_w = 2500.0
discharge_power_w = 3000.0
min_soc_pct = 20.0
max_soc_pct = 90.0
remove_event_after_use = true
"#;
        let load_tmp = std::env::temp_dir().join(format!("sites-vpp-{}.toml", std::process::id()));
        std::fs::write(&load_tmp, toml).unwrap();
        let cfg = (TomlConfig {
            path: load_tmp.clone(),
        })
        .load()
        .expect("load");
        let settings = cfg.sites[0].vpp.as_ref().expect("vpp settings load");
        assert_eq!(settings.foxess_device_sn, "FOX-123");
        assert_eq!(settings.axle_api_key, "${AXLE_API_KEY_S1}");
        assert!(settings.remove_event_after_use);

        let rt_tmp = std::env::temp_dir().join(format!("sites-vpp-rt-{}.toml", std::process::id()));
        let store = TomlConfig {
            path: rt_tmp.clone(),
        };
        store.save(&cfg).expect("save");
        let back = store.load().expect("reload");
        assert_eq!(back.sites[0].vpp, cfg.sites[0].vpp);
        let _ = std::fs::remove_file(&load_tmp);
        let _ = std::fs::remove_file(&rt_tmp);
    }

    /// A per-source FoxESS polling override survives load → save → load.
    #[test]
    fn foxess_poll_override_round_trip() {
        let toml = r#"
[server]
ws_addr = "127.0.0.1:0"
poll_ms = 1000

[[site]]
id = "s1"
name = "Site 1"

[[inverter]]
site = "s1"
id = "fox-1"
name = "FoxESS"
manufacturer = "FoxESS"
model = "H1"
[inverter.source]
type = "foxess_cloud"
device_sn = "FOX-123"
api_key = "${FOXESS_API_KEY}"
poll_ms = 300000
"#;
        let load_tmp =
            std::env::temp_dir().join(format!("sites-foxess-poll-{}.toml", std::process::id()));
        std::fs::write(&load_tmp, toml).unwrap();
        let cfg = (TomlConfig {
            path: load_tmp.clone(),
        })
        .load()
        .expect("load");

        let poll_ms = match cfg.sites[0].inverters[0].source.as_ref().unwrap() {
            DataSource::FoxessCloud { poll_ms, .. } => *poll_ms,
            other => panic!("expected FoxESS source, got {other:?}"),
        };
        assert_eq!(poll_ms, Some(300_000));

        let round_trip_tmp =
            std::env::temp_dir().join(format!("sites-foxess-poll-rt-{}.toml", std::process::id()));
        let store = TomlConfig {
            path: round_trip_tmp.clone(),
        };
        store.save(&cfg).expect("save");
        let back = store.load().expect("reload");
        let poll_ms = match back.sites[0].inverters[0].source.as_ref().unwrap() {
            DataSource::FoxessCloud { poll_ms, .. } => *poll_ms,
            other => panic!("expected FoxESS source, got {other:?}"),
        };
        assert_eq!(poll_ms, Some(300_000));

        let _ = std::fs::remove_file(&load_tmp);
        let _ = std::fs::remove_file(&round_trip_tmp);
    }

    #[test]
    fn foxess_pv_source_round_trip() {
        use crate::domain::FoxessPvSource;
        for (key, expected) in [
            ("", FoxessPvSource::Strings),
            ("pv_source = \"strings\"", FoxessPvSource::Strings),
            ("pv_source = \"meter2\"", FoxessPvSource::Meter2),
        ] {
            let input = format!(
                r#"
    [server]
    ws_addr = "127.0.0.1:0"
    poll_ms = 1000
    [[site]]
    id = "s1"
    name = "Site 1"
    [[inverter]]
    site = "s1"
    id = "fox-1"
    name = "FoxESS"
    manufacturer = "FoxESS"
    model = "AC1-5.0-E"
    [inverter.source]
    type = "foxess_cloud"
    device_sn = "FOX-123"
    api_key = "${{FOXESS_API_KEY}}"
    {key}
    "#
            );
            let path = std::env::temp_dir().join(format!("sites-pv-source-{}.toml", std::process::id()));
            std::fs::write(&path, &input).unwrap();
            let store = TomlConfig { path: path.clone() };
            let cfg = store.load().unwrap();
            let check = |cfg: &AppConfig| {
                let Some(DataSource::FoxessCloud { pv_source, .. }) = &cfg.sites[0].inverters[0].source
                else {
                    panic!("expected FoxESS source");
                };
                assert_eq!(*pv_source, expected);
            };
            check(&cfg);
            store.save(&cfg).unwrap();
            let saved = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                saved.contains("pv_source"),
                expected == FoxessPvSource::Meter2
            );
            check(&store.load().unwrap());
            std::fs::remove_file(path).unwrap();
        }
    }

    /// A battery row pointing at a non-existent inverter fails the load (mirrors
    /// the inverter→site FK check).
    #[test]
    fn dangling_battery_inverter_ref_is_rejected() {
        let toml = r#"
[server]
ws_addr = "127.0.0.1:0"
poll_ms = 1000

[[site]]
id = "s1"
name = "Site 1"

[[battery]]
site = "s1"
inverter = "nope"
id = "b1"
name = "Pack"
manufacturer = "Dala"
model = "Battery Emulator"
[battery.source]
type = "mqtt"
host = "192.0.2.1"
port = 1883
base_topic = "bms/x"
map = "dala_battery_emulator"
"#;
        let tmp = std::env::temp_dir().join(format!("sites-bad-{}.toml", std::process::id()));
        std::fs::write(&tmp, toml).unwrap();
        let err = (TomlConfig { path: tmp.clone() })
            .load()
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown inverter"), "got: {err}");
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
#[path = "configuration_docs.rs"]
pub(super) mod configuration_docs;

#[cfg(test)]
mod energy_provider_config_tests {
    use super::*;

    #[test]
    fn octopus_registry_spelling_round_trips_with_the_shared_policy() {
        let input = include_str!("../../../config/examples/energy-provider-generic.toml");
        let config = TomlConfig::parse(input).unwrap();
        let octopus = config.sites[0].octopus.as_ref().unwrap();
        assert!(octopus.declared_as_provider);
        assert!(octopus.dry_run);
        assert!(!octopus.auto_join);
        assert_eq!(octopus.charge_power_w, Some(3_000.0));

        let scratch = tempfile::tempdir().unwrap();
        let store = TomlConfig { path: scratch.path().join("config.toml") };
        store.save(&config).unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(saved.contains("[[site.energy_provider]]"));
        assert_eq!(store.load().unwrap().sites[0].octopus.as_ref(), Some(octopus));
    }
}
