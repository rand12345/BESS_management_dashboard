use crate::domain::{AlertRule, EnergyProviderConfig, FlexPolicy, OctopusSiteCfg};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Site {
    pub id: String,
    pub name: String,
    pub inverters: Vec<Inverter>,
    /// Optional plant metadata, authored in TOML and surfaced verbatim through
    /// REST. Empty values are not replaced with inferred defaults.
    #[serde(default)]
    pub meta: SiteMeta,
    /// Modular alert rules (thresholds + delivery channels). Edited via the
    /// REST API; persisted with the site. Empty by default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alert_rules: Vec<AlertRule>,
    /// Legacy peripheral rows retained solely for configuration compatibility.
    /// They have no public API or dashboard representation until a real source
    /// is implemented.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peripherals: Vec<Peripheral>,
    /// Optional cloud/VPP integration for this site. Credentials are always
    /// environment-variable references (for example `${AXLE_API_HOME}`), never
    /// plaintext API keys in the configuration file or browser response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpp: Option<VppSettings>,
    /// Per-site Octopus account and event policy. This is deliberately stored
    /// on the site so account identifiers and actions cannot bleed across sites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub octopus: Option<OctopusSiteCfg>,
    /// Plugin settings are private to the config loader and provider factory.
    #[serde(skip)]
    pub energy_provider: Option<EnergyProviderConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tariff: Option<super::cost::TariffConfig>,
}

/// Per-site mapping and policy for FoxESS Cloud + Axle VPP.
///
/// `charge_power_w` and `discharge_power_w` are positive limits; the Axle
/// event direction decides which limit is applied. `min_soc_pct` and
/// `max_soc_pct` form the allowed battery operating window for a VPP event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VppSettings {
    /// FoxESS device serial number belonging to this site.
    pub foxess_device_sn: String,
    /// Environment reference, for example `${FOXESS_API_KEY_HOME}`.
    pub foxess_api_key: String,
    /// Environment reference unique to this Axle-managed site.
    pub axle_api_key: String,
    pub charge_power_w: f64,
    pub discharge_power_w: f64,
    pub min_soc_pct: f64,
    pub max_soc_pct: f64,
    /// Remove the matching final scheduler entry after a matching Axle event
    /// has been successfully used once.
    #[serde(default)]
    pub remove_event_after_use: bool,
}

impl VppSettings {
    /// Validate settings before persistence. Keys must be references so an API
    /// key cannot be accidentally written into TOML or returned through REST.
    pub fn validate(&self) -> Result<(), String> {
        if self.foxess_device_sn.trim().is_empty() {
            return Err("FoxESS device serial is required".into());
        }
        for (label, value) in [
            ("FoxESS API key", &self.foxess_api_key),
            ("Axle API key", &self.axle_api_key),
        ] {
            if !is_env_ref(value) {
                return Err(format!(
                    "{label} must be an environment reference such as ${{MY_KEY}}"
                ));
            }
        }
        if !self.charge_power_w.is_finite() || self.charge_power_w < 0.0 {
            return Err("charge power must be a non-negative number of watts".into());
        }
        if !self.discharge_power_w.is_finite() || self.discharge_power_w < 0.0 {
            return Err("discharge power must be a non-negative number of watts".into());
        }
        if !self.min_soc_pct.is_finite()
            || !self.max_soc_pct.is_finite()
            || !(0.0..=100.0).contains(&self.min_soc_pct)
            || !(0.0..=100.0).contains(&self.max_soc_pct)
            || self.min_soc_pct > self.max_soc_pct
        {
            return Err(
                "SOC bounds must be between 0 and 100, with minimum no greater than maximum".into(),
            );
        }
        Ok(())
    }
}

fn is_env_ref(value: &str) -> bool {
    let Some(name) = value.strip_prefix("${").and_then(|v| v.strip_suffix('}')) else {
        return false;
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A legacy site-level peripheral configuration shape. It is not exposed or
/// provisionable while it lacks a real telemetry adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Peripheral {
    pub id: String,
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    pub kind: PeripheralKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<DataSource>,
}

/// Which kind of site peripheral. Drives the `Device.category` string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeripheralKind {
    Meter,
    Datalogger,
}

impl PeripheralKind {
    /// The `Device.category` label shown in the UI / Devices API.
    pub fn category(self) -> &'static str {
        match self {
            PeripheralKind::Meter => "Meter",
            PeripheralKind::Datalogger => "DataLogger",
        }
    }
}

/// Administrative metadata about a site/plant. All fields optional.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SiteMeta {
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub commissioned: String, // authored date, e.g. "2022-09-21"
    #[serde(default)]
    pub system_size_kwp: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Inverter {
    pub id: String,
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    /// The inverter's own telemetry source. `None` remains readable for legacy
    /// configuration compatibility, but never appears in the live device API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<DataSource>,
    /// Batteries wired to this inverter. A Battery can never attach to a Site
    /// without a parent Inverter, so it lives here — never directly on a Site.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub batteries: Vec<Battery>,
}

/// A battery/BMS pack attached to an `Inverter`. Carries its own data source
/// (MQTT today; Modbus possible in future) decoded through a `[models.*]` map
/// into the standardised BMS telemetry fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Battery {
    pub id: String,
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    pub source: DataSource,
}

/// Solar measurement for a FoxESS inverter. AC-coupled battery units use meter2.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoxessPvSource {
    #[default]
    Strings,
    Meter2,
}

impl FoxessPvSource {
    fn is_default(&self) -> bool {
        *self == Self::Strings
    }
}

impl Site {
    pub fn flex_policy(&self) -> Option<&FlexPolicy> {
        self.octopus.as_ref().map(|config| &config.policy)
            .or_else(|| self.energy_provider.as_ref().map(|config| &config.policy))
    }

    pub fn flex_policy_mut(&mut self) -> Option<&mut FlexPolicy> {
        self.octopus.as_mut().map(|config| &mut config.policy)
            .or_else(|| self.energy_provider.as_mut().map(|config| &mut config.policy))
    }

    pub fn uses_meter2_solar(&self) -> bool {
        self.inverters.iter().any(|inverter| {
            matches!(
                inverter.source,
                Some(DataSource::FoxessCloud {
                    pv_source: FoxessPvSource::Meter2,
                    ..
                })
            )
        })
    }
}

/// Per-inverter data source. `map` names the TOML model mapping used to
/// decode this source into the standard `Telemetry` abstraction.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DataSource {
    /// In-process telemetry for the demo and example site.
    Simulated,
    ModbusTcp {
        host: String,
        port: u16,
        #[serde(default = "unit_default")]
        unit: u8,
        map: String,
    },
    Mqtt {
        host: String,
        port: u16,
        base_topic: String,
        map: String,
        /// Maximum age of a mapped field, measured from its receipt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stale_after_secs: Option<std::num::NonZeroU64>,
        /// Broker username. Stored as an env-ref (e.g. "${MQTT_USER}") and
        /// resolved at connect time — never persisted in plaintext.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
        /// Broker password env-ref (e.g. "${MQTT_PASSWORD}"). Resolved at
        /// connect time; redacted by the REST layer on read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
    },
    /// Signed FoxESS Cloud Open API source. `api_key` is an environment
    /// reference (for example `${FOXESS_APIKEY}`), never a plaintext token.
    FoxessCloud {
        device_sn: String,
        api_key: String,
        /// Optional cloud polling cadence in milliseconds. The supervisor
        /// always floors this at 60 seconds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        poll_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "FoxessPvSource::is_default")]
        pv_source: FoxessPvSource,
    },
    /// Extra fields for drivers added through the telemetry registry.
    #[serde(untagged)]
    Plugin(PluginSource),
}

/// A source whose settings are decoded by its registered adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginSource {
    #[serde(rename = "type")]
    pub name: String,
    #[serde(flatten)]
    pub settings: toml::Table,
}

impl DataSource {
    /// Wire type shared by TOML, REST, and the telemetry registry.
    pub fn kind(&self) -> &str {
        match self {
            Self::Simulated => "simulated",
            Self::ModbusTcp { .. } => "modbus_tcp",
            Self::Mqtt { .. } => "mqtt",
            Self::FoxessCloud { .. } => "foxess_cloud",
            Self::Plugin(plugin) => &plugin.name,
        }
    }
}

/// Resolve a credential value: `${VAR}` is replaced by the environment variable
/// `VAR` (empty if unset); any other string is returned unchanged. Used at
/// connect time so plaintext secrets never live in the config or the binary.
pub fn resolve_secret(v: &str) -> String {
    if let Some(name) = v.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        std::env::var(name).unwrap_or_default()
    } else {
        v.to_string()
    }
}

fn unit_default() -> u8 {
    1
}
