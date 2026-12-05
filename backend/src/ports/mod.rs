//! Hexagonal ports: the contracts the app core depends on. Adapters implement
//! these; the core never references concrete infra.
use crate::domain::{AlertThresholds, AxleEvent, FlexEvent, Inverter, MoneyBreakerStatus, Site, Snapshot, Telemetry};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

mod scheduler;
pub use scheduler::*;

/// Process role, derived once at startup.  This is deliberately not a TOML
/// setting: an untrusted or stale configuration must not be able to turn a
/// shadow into a writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstanceMode {
    shadow: bool,
}

impl InstanceMode {
    /// Read the process shadow switch from BESS_SHADOW.
    pub fn from_env() -> Self {
        Self { shadow: std::env::var("BESS_SHADOW").as_deref() == Ok("1") }
    }

    /// Construct the normal writing mode.
    pub const fn production() -> Self { Self { shadow: false } }
    /// Return whether this instance is observing only.
    pub const fn is_shadow(self) -> bool { self.shadow }
    /// Return the instance label used by history.
    pub const fn tag(self) -> &'static str { if self.shadow { "shadow" } else { "production" } }

    /// The state store holds scheduler receipts and a sticky money breaker, so
    /// sharing it between processes would make shadow observations look live.
    pub fn apply(&self, config: &mut AppConfig) {
        if !self.shadow { return; }
        for site in &mut config.sites {
            let generic = site.energy_provider.is_some();
            if let Some(policy) = site.flex_policy_mut() {
                policy.dry_run = true;
                if generic {
                    policy.auto_join = false;
                }
                policy.state_path = shadow_state_path(&policy.state_path);
            }
        }
    }
}

fn shadow_state_path(path: &str) -> String {
    if path.ends_with(".shadow.json") { return path.to_owned(); }
    let path = std::path::Path::new(path);
    let file = path.file_name().and_then(|value| value.to_str()).unwrap_or("octopus-state.json");
    let shadow_file = match file.strip_suffix(".json") {
        Some(stem) => format!("{stem}.shadow.json"),
        None => format!("{file}.shadow"),
    };
    path.parent().filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.join(&shadow_file).to_string_lossy().into_owned())
        .unwrap_or(shadow_file)
}

#[cfg(test)]
mod instance_mode_tests {
    use super::*;

    #[test]
    fn shadow_state_file_is_distinct_from_production() {
        let source = std::path::Path::new("config").join("octopus-state.json");
        let expected = source.with_file_name("octopus-state.shadow.json");
        assert_eq!(std::path::PathBuf::from(shadow_state_path(source.to_str().unwrap())), expected);
    }
}

/// A connection or payload failure reported by a telemetry adapter.
#[derive(Debug, thiserror::Error)]
pub enum SourceErr {
    /// The device or transport could not deliver a response.
    #[error("connect: {0}")]
    Conn(String),
    /// The response could not be interpreted as telemetry.
    #[error("decode: {0}")]
    Decode(String),
}

/// A live telemetry source for one inverter. Polled by the app loop;
/// push sources (MQTT) return current readings from their cache.
pub trait TelemetrySource: Send {
    /// Return a normalized sample or the reason this poll failed.
    fn read(&mut self) -> impl std::future::Future<Output = Result<Telemetry, SourceErr>> + Send;
}

/// Loads the application configuration (sites + model mappings).
pub trait ConfigRepo {
    /// Load and decode the configured topology and settings.
    fn load(&self) -> anyhow::Result<AppConfig>;
}

/// Persists the application configuration back to its backing store.
/// Separate from `ConfigRepo` so read-only consumers never gain write access.
/// `Send + Sync` so a single store can be shared across async handlers.
pub trait ConfigStore: Send + Sync {
    /// Return the persisted configuration path when available.
    fn config_path(&self) -> Option<std::path::PathBuf> { None }
    /// Persist the supplied configuration.
    fn save(&self, cfg: &AppConfig) -> anyhow::Result<()>;
}

/// Runtime config service: read the live config and atomically apply edits
/// (persist + hot-reload running tasks). The driving adapter (REST) depends on
/// this port, not on the concrete supervisor — keeping the hexagonal boundary.
pub trait ConfigService: Send + Sync {
    /// Return the backend-owned Octopus credentials path if available.
    fn octopus_secrets_path(&self) -> Option<std::path::PathBuf> { None }
    /// Refresh the runtime client after a credentials edit.
    fn refresh_octopus_credentials(&self, _site: &str) {}
    /// REST writes are categorically unavailable to a shadow process.
    fn is_shadow(&self) -> bool { false }
    /// A clone of the current live configuration.
    fn snapshot(&self) -> AppConfig;
    /// Replace the site set wholesale, persist it, and reconcile running tasks
    /// to match (spawn new / restart changed / stop removed). Err = save failed.
    fn commit_sites(&self, sites: Vec<Site>) -> Result<(), String>;
    /// Replace both the site set and the orphan pool atomically, persist, and
    /// reconcile. Used when a device moves between a site and the unassigned
    /// pool (both ends change at once). Err = save failed.
    fn commit_topology(&self, sites: Vec<Site>, orphans: Vec<Inverter>) -> Result<(), String>;
    /// Replace the model-map set, persist, and reconcile. A model change alters
    /// the per-inverter signature, so affected poll tasks restart. Err = save
    /// failed.
    fn commit_models(&self, models: BTreeMap<String, ModelMap>) -> Result<(), String>;
}

/// Fans a normalised snapshot out to all connected WebSocket clients.
pub trait WsPublisher: Send + Sync {
    /// Cache and fan out one normalized snapshot.
    fn publish(&self, snap: Snapshot);
}

// --- Historical store (time-series persistence) -----------------------------

/// One telemetry sample to persist.
#[derive(Debug, Clone)]
pub struct HistPoint {
    /// Owning site identifier.
    pub site: String,
    /// Inverter or parent inverter identifier.
    pub inverter: String,
    /// Battery identifier for samples from a BMS.
    pub battery: Option<String>,
    /// Sample Unix time in milliseconds.
    pub ts_ms: i64,
    /// Whether the source read succeeded.
    pub online: bool,
    /// Normalized readings from the source.
    pub telemetry: Telemetry,
}

/// A request for a downsampled, multi-field series (drives the charts).
#[derive(Debug, Clone)]
pub struct SeriesQuery {
    /// Site to query.
    pub site: String,
    /// Optional battery filter within the site.
    pub battery: Option<String>,
    /// Fields in the requested output order.
    pub fields: Vec<String>,
    /// Start of the query in Unix milliseconds.
    pub from_ms: i64,
    /// End of the query in Unix milliseconds.
    pub to_ms: i64,
    /// Aggregation bucket size in seconds.
    pub window_s: u64,
}

/// One row of a queried series: a timestamp and one value per requested field.
#[derive(Debug, Clone, Serialize)]
pub struct SeriesPoint {
    /// Bucket timestamp in Unix milliseconds.
    pub t: i64, // epoch ms
    /// Values in request field order, with gaps represented by null.
    pub v: Vec<Option<f64>>,
}

/// Aggregate stats for one field over a range.
#[derive(Debug, Clone, Default, Serialize)]
pub struct FieldStats {
    /// Lowest observed value.
    pub min: Option<f64>,
    /// Highest observed value.
    pub max: Option<f64>,
    /// Arithmetic mean of observed values.
    pub mean: Option<f64>,
    /// Latest observed value.
    pub last: Option<f64>,
    /// Number of recorded values.
    pub count: u64,
}

/// A persisted alert transition (raise/clear) — the durable alert log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertRecord {
    /// Owning site identifier.
    pub site: String,
    /// Source device identifier.
    pub device: String,
    /// Stable alert identifier.
    pub code: String,
    /// Alert severity label.
    pub severity: String,
    /// Human-readable description.
    pub message: String,
    /// True on a raise and false on a clear.
    pub active: bool,
    /// Transition time in Unix milliseconds.
    pub ts_ms: i64,
}

/// One traceable Octopus/FoxESS control decision. Like alert writes, this is
/// enqueued without waiting for the history database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlexAuditRecord {
    /// Owning site identifier.
    pub site: String,
    /// Provider event identifier.
    pub event_code: String,
    /// Operation or decision being audited.
    pub action: String,
    /// Recorded disposition of the action.
    pub outcome: String,
    /// Whether the recorded action was a dry run.
    pub dry_run: bool,
    /// Action-specific diagnostic details.
    pub details: String,
    /// Audit timestamp in Unix milliseconds.
    pub ts_ms: i64,
}

/// Time-series persistence for telemetry, alerts, and control audits. Writes
/// for samples and audit events enqueue without waiting; reads and ledger operations are async.
#[async_trait::async_trait]
pub trait HistoryStore: Send + Sync {
    /// Drain queued writes at process shutdown.
    async fn shutdown(&self) -> Result<(), String> { Ok(()) }
    /// Optional cost ledger operations. Existing stores retain their behaviour.
    fn cost_ledger_enabled(&self) -> bool { false }
    /// Prepare storage for half-hour energy and tariff data.
    async fn prepare_cost_ledger(&self) -> Result<(), String> { Ok(()) }
    /// Read grouped cumulative meter counters for ledger derivation.
    async fn cost_counters(&self, _site: &str, _from: i64, _to: i64) -> Result<Vec<Vec<crate::domain::cost::CounterRow>>, String> { Ok(vec![]) }
    /// Read persisted half-hour energy slots.
    async fn energy_slots(&self, _site: &str, _from: i64, _to: i64) -> Result<Vec<crate::domain::cost::EnergySlot>, String> { Ok(vec![]) }
    /// Persist half-hour energy slots for the site.
    async fn write_energy_slots(&self, _site: &str, _slots: &[crate::domain::cost::EnergySlot]) -> Result<(), String> { Ok(()) }
    /// Read the tariff rate intervals recorded for the site.
    async fn tariff_rates(&self, _site: &str) -> Result<Vec<crate::domain::cost::TariffRate>, String> { Ok(vec![]) }
    /// Persist the supplied tariff rate intervals.
    async fn write_tariff_rates(&self, _site: &str, _rates: &[crate::domain::cost::TariffRate]) -> Result<(), String> { Ok(()) }
    /// Negated meter2 kW integrated per inverter into UTC half-hour kWh,
    /// summed by bucket and clamped at zero. Missing buckets are omitted.
    async fn meter2_solar_slots(&self, _site: &str, _from: i64, _to: i64) -> Result<BTreeMap<i64, f64>, String> {
        Ok(BTreeMap::new())
    }
    /// Persist one telemetry sample (non-blocking enqueue).
    fn record(&self, p: HistPoint);
    /// Persist one alert transition (non-blocking enqueue).
    fn record_alert(&self, a: AlertRecord);
    /// Persist one Octopus join or scheduler-write decision (non-blocking enqueue).
    fn record_flex_audit(&self, a: FlexAuditRecord);
    /// Downsampled multi-field series for charts.
    async fn series(&self, q: SeriesQuery) -> Result<Vec<SeriesPoint>, String>;
    /// Per cumulative-counter field, the sum across the site's inverters of
    /// each inverter's spread (max − min) over `[from_ms, to_ms]` — i.e. the
    /// net increase over the window. Counters are monotonic lifetime totals,
    /// so this is "how much accrued during the window" and self-resets when the
    /// window is re-anchored to local midnight each day. Fields with no points
    /// are omitted from the map. The explicit `meterPower2` field
    /// requests negated power integration in kWh instead of a counter spread;
    /// it is summed per inverter and the final total is clamped to zero.
    async fn daily_counter_totals(
        &self,
        _site: &str,
        _from_ms: i64,
        _to_ms: i64,
        _fields: &[&str],
    ) -> Result<BTreeMap<String, f64>, String> {
        Ok(BTreeMap::new())
    }
    /// min/max/mean/last/count for one field over a range.
    async fn stats(
        &self,
        site: &str,
        battery: Option<&str>,
        field: &str,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<FieldStats, String>;
    /// Alert event log over a range, newest first, optionally site-scoped.
    async fn alert_history(
        &self,
        site: Option<&str>,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<AlertRecord>, String>;
}

/// Generates a natural-language summary from report statistics. Optional by
/// design: if it is absent or fails, the report is still returned without one.
#[async_trait::async_trait]
pub trait Narrator: Send + Sync {
    /// Generate report prose from the supplied prompt.
    async fn narrate(&self, prompt: &str) -> Result<String, String>;
}

/// Keeps an external allow-list — the Cloudflare Access policy that fronts the
/// public dashboard — in sync with the configured users. Optional by design:
/// when absent, the admin panel still edits `users.toml`. Implementations fail
/// closed, returning the error rather than silently dropping it.
#[async_trait::async_trait]
pub trait AccessPolicySync: Send + Sync {
    /// Make the external allow-list contain exactly `emails`.
    async fn set_allowed_emails(&self, emails: &[String]) -> Result<(), String>;
}

/// Optional operations available on a site-scoped provider.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProviderCapabilities {
    pub requires_join: bool,
    pub supports_booking: bool,
    pub has_credits: bool,
    pub has_tariffs: bool,
    /// A local-week budget for capacity-booked events, if the provider imposes one.
    pub weekly_booking_limit: Option<u32>,
}

/// Site-scoped flexibility provider and optional tariff data source.
#[async_trait::async_trait]
pub trait EnergyProvider: Send + Sync {
    fn capabilities(&self) -> ProviderCapabilities { ProviderCapabilities::default() }

    /// Return observed event evidence for cost accounting.
    fn cost_events(&self) -> Vec<crate::domain::cost::CostEvent> { vec![] }
    /// Read-only tariffs and billed consumption, sharing this site's Octopus key
    /// resolution and health. Fakes can supply inputs without any HTTP.
    async fn cost_inputs(&self, _from: i64, _to: i64, _meter_from: i64) -> Result<crate::domain::cost::CostInputs,String> { Err("provider does not support cost inputs".into()) }
    /// Return sanitized observations about upstream polling.
    fn integration_health(&self) -> ProviderHealth { ProviderHealth::default() }
    /// Record the next scheduled poll time in Unix milliseconds.
    fn next_poll_at(&self, _stamp: i64) {}
    /// Check that the credentials can read the configured account.
    async fn validate_account(&self) -> Result<bool, String> { Err("provider does not support account validation".into()) }
    /// Fetch and normalize the current upstream event listing.
    async fn events(&self) -> Result<Vec<FlexEvent>, String>;
    /// Read-only balance from this source's last account poll. Never fetch on a
    /// dashboard request; unknown is distinct from a zero balance.
    fn credits(&self) -> Option<ProviderCredits> { None }
    /// Request participation in an event.
    async fn join(&self, _event_code: &str) -> Result<(), FlexMutationError> {
        Err(FlexMutationError { error_code: None, message: "provider does not support joining".into() })
    }
    /// Reserve a place in a capacity-booked event.
    async fn book(&self, _event_code: &str) -> Result<(), FlexMutationError> {
        Err(FlexMutationError { error_code: None, message: "provider does not support booking".into() })
    }
}

/// Compatibility name for existing provider implementations.
pub use EnergyProvider as FlexEventSource;

/// Last observed token balance for a provider account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCredits {
    /// Number of tokens reported by the provider.
    pub token_balance: u32,
    /// Observation time in Unix milliseconds.
    pub updated_at_ms: i64,
}

pub use ProviderCredits as OctopusCredits;

/// A failed provider account mutation. An error code marks an explicit upstream refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlexMutationError {
    /// Provider refusal code, when available.
    pub error_code: Option<String>,
    /// Sanitized failure description.
    pub message: String,
}

impl std::fmt::Display for FlexMutationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message.fmt(formatter)
    }
}

impl std::error::Error for FlexMutationError {}

/// Durable record of a provider refusal associated with an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OctopusRefusal {
    /// Mutation the provider declined.
    pub operation: String,
    /// Provider error code.
    pub code: String,
    /// Sanitized provider message.
    pub message: String,
    /// First refusal in Unix milliseconds.
    pub first_ms: i64,
    /// Most recent refusal in Unix milliseconds.
    pub last_ms: i64,
    /// Number of recorded attempts.
    pub attempts: u64,
}

/// Read-only event reader for an Axle account.
#[async_trait::async_trait]
pub trait AxleEventSource: Send + Sync {
    /// Events that have not yet ended, soonest first. Empty when Axle has none.
    async fn events(&self) -> Result<Vec<AxleEvent>, String>;
}

/// Constructs a read-only Axle source from an already resolved key. Keeping
/// resolution in the REST adapter ensures configuration retains only `${ENV}`
/// references and makes the request path fixture-testable without a network.
pub trait AxleEventSourceFactory: Send + Sync {
    /// Build a reader with the already-resolved account key.
    fn source(&self, resolved_api_key: String) -> Result<Arc<dyn AxleEventSource>, String>;
}

/// Read-only projection of the supervisor's latest provider poll.
/// REST uses this cache rather than issuing a second upstream request.
pub trait FlexEventReader: Send + Sync {
    /// Read the latest sanitized health for a site.
    fn integration_health(&self, _site: &str) -> OctopusHealth { OctopusHealth::default() }
    /// Return cached events or the latest poll failure.
    fn events_for_site(&self, site: &str) -> Result<Vec<FlexEvent>, String>;
    /// Whether the site's running provider supplies tariff input.
    fn has_tariffs(&self, _site: &str) -> bool { false }
    /// Return the most recently observed balance for the site.
    fn credits_for_site(&self, _site: &str) -> Option<OctopusCredits> { None }
    /// Last explicit Octopus refusal for this event, if one is still retained.
    fn octopus_refusal(&self, _site: &str, _event_code: &str) -> Option<OctopusRefusal> {
        None
    }
    /// Current durable FoxESS write conflict/failure, shown with an event like
    /// an Octopus refusal so a blocked schedule cannot be silent.
    fn scheduler_write_failure(&self, _site: &str, _event_code: &str) -> Option<String> {
        None
    }
    /// Raw receipt-owned scheduler groups for dashboard safety labelling. The
    /// default keeps non-supervisor readers read-only and unlabelled.
    fn temporary_scheduler_groups(&self, _site: &str) -> Vec<serde_json::Value> {
        Vec::new()
    }
    /// Report-only third-party scheduler disappearance warnings. This port
    /// deliberately has no restoration mutation.
    fn scheduler_wipe_warnings(&self, _site: &str) -> Vec<String> {
        Vec::new()
    }
    /// Durable money-breaker projection and explicit human reset. Default
    /// readers stay read-only and report no breaker rather than fabricating an
    /// armed state.
    fn money_breaker_status(&self, _site: &str) -> Option<MoneyBreakerStatus> {
        None
    }
    /// Clear a tripped site breaker on an explicit operator request.
    fn reset_money_breaker(&self, _site: &str) -> Result<MoneyBreakerStatus, String> {
        Err("money breaker is unavailable".into())
    }
}

// --- Config DTOs (filled by the TOML adapter) -------------------------------

/// HTTP listener, UI assets, and default polling configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerCfg {
    /// Socket address shared by HTTP and WebSocket.
    #[serde(default = "default_bind")]
    pub ws_addr: String,
    /// Default interval between successful local source polls.
    #[serde(default = "poll_default")]
    pub poll_ms: u64,
    /// Optional directory for an externally supplied UI build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_dir: Option<std::path::PathBuf>,
}

fn default_bind() -> String { "127.0.0.1:8080".into() }

impl Default for ServerCfg {
    fn default() -> Self {
        Self { ws_addr: default_bind(), poll_ms: poll_default(), ui_dir: None }
    }
}

/// Persistence backend selected at process startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryBackend {
    /// Local SQLite history.
    Sqlite,
    /// InfluxDB history through the legacy HTTP adapter.
    Influx,
    /// Disable persistent history.
    None,
}

/// Selection and settings for telemetry and access history.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HistoryCfg {
    /// Explicit backend selection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<HistoryBackend>,
    /// SQLite database path relative to the data directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<std::path::PathBuf>,
    /// Retention period for SQLite records.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_days: Option<u32>,
    /// Legacy InfluxDB HTTP URL or environment reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Legacy InfluxDB database name or environment reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db: Option<String>,
    /// Legacy InfluxDB enable switch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl HistoryCfg {
    /// Return the InfluxDB database name or environment reference.
    pub fn influx_db(&self) -> &str {
        self.db.as_deref().unwrap_or("bess")
    }

    /// Select the explicit backend, legacy InfluxDB, or default SQLite.
    pub fn selected_backend(&self) -> HistoryBackend {
        if let Some(backend) = self.backend {
            return backend;
        }
        if self.url.is_some() || self.db.is_some() || self.enabled.is_some() {
            tracing::warn!("Legacy history settings are deprecated. Set [history] backend explicitly.");
            if self.enabled == Some(false) { HistoryBackend::None } else { HistoryBackend::Influx }
        } else {
            HistoryBackend::Sqlite
        }
    }
}

/// Configuration for an optional report narrator. Secrets stay as references.
#[derive(Clone, Serialize, Deserialize)]
pub struct NarrativeCfg {
    /// Whether report requests may call the provider.
    #[serde(default)]
    pub enabled: bool,
    /// Provider name from the narrator registry.
    #[serde(default = "narrative_provider_default")]
    pub provider: String,
    /// Provider base URL. Ollama and Anthropic have provider-specific defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Provider model identifier, required when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional environment reference for the provider credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Deadline in seconds for the entire HTTP request.
    #[serde(default = "narrative_timeout_default")]
    pub timeout_secs: u64,
    /// Maximum generated tokens requested from the provider.
    #[serde(default = "narrative_tokens_default")]
    pub max_tokens: u32,
}

impl std::fmt::Debug for NarrativeCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NarrativeCfg")
            .field("enabled", &self.enabled)
            .field("provider", &self.provider)
            .field("url", &self.url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .field("timeout_secs", &self.timeout_secs)
            .field("max_tokens", &self.max_tokens)
            .finish()
    }
}

impl NarrativeCfg {
    /// Reject literal keys and values that cannot bound generation.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.api_key.as_deref().is_some_and(|value| !is_env_ref(value)) {
            return Err("[narrative] api_key must be an environment reference");
        }
        if self.timeout_secs == 0 || self.max_tokens == 0 {
            return Err("[narrative] timeout_secs and max_tokens must be positive");
        }
        if self.enabled && self.model.as_deref().is_none_or(|model| model.trim().is_empty()) {
            return Err("[narrative] model is required when enabled");
        }
        Ok(())
    }
}

fn narrative_provider_default() -> String {
    "ollama".into()
}

fn narrative_timeout_default() -> u64 {
    60
}

fn narrative_tokens_default() -> u32 {
    800
}

/// Deprecated Ollama-only settings accepted for migration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OllamaCfg {
    /// Ollama server base URL.
    pub url: String,
    /// Model identifier to send to the server.
    pub model: String,
    /// Whether the legacy narrator is enabled.
    #[serde(default = "ollama_enabled_default")]
    pub enabled: bool,
}

impl From<OllamaCfg> for NarrativeCfg {
    fn from(legacy: OllamaCfg) -> Self {
        Self {
            enabled: legacy.enabled,
            provider: narrative_provider_default(),
            url: Some(legacy.url),
            model: Some(legacy.model),
            api_key: None,
            timeout_secs: 45,
            max_tokens: 220,
        }
    }
}

/// Process-wide owner notification channel.  The target is deliberately an
/// environment reference: config and logs must never contain a webhook secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifyCfg {
    /// Environment reference for the destination URL.
    pub webhook_url: String,
    /// Payload format for owner notifications.
    #[serde(default = "notify_format_default")]
    pub format: NotifyFormat,
    /// Whether the process attempts delivery.
    #[serde(default)]
    pub enabled: bool,
}

/// Supported owner notification payload formats.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotifyFormat {
    /// Structured JSON with notification metadata.
    #[default]
    Json,
    /// Plain-text notification for an ntfy endpoint.
    Ntfy,
}

impl NotifyCfg {
    pub fn validate(&self) -> Result<(), String> {
        if !is_env_ref(&self.webhook_url) {
            return Err("notify webhook URL must be an environment reference such as ${NOTIFY_WEBHOOK_URL}".into());
        }
        Ok(())
    }
}

fn notify_format_default() -> NotifyFormat { NotifyFormat::Json }


/// Process-wide policy for deriving request permissions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Grant admin access to every request.
    #[default]
    Open,
    /// Apply peer CIDRs and, when configured, verified user identity.
    Network,
}

/// Network access and trusted proxy policy.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthSettings {
    /// Role selection policy.
    #[serde(default)]
    pub mode: AuthMode,
    /// IPv4 networks whose direct peers receive administrator privileges.
    #[serde(default)]
    pub admin_cidrs: Vec<String>,
    /// Enable identity processing for requests from a trusted loopback proxy.
    #[serde(default)]
    pub trust_loopback_proxy: bool,
}

/// Compatibility settings for the deprecated tailnet admin network.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyAdmin {
    /// Legacy IPv4 administrator range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_cidr: Option<String>,
}

/// Cloudflare Access token verification and optional policy sync settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CfAccessCfg {
    /// Cloudflare Access team domain; consumed by the JWT validator.
    pub team_domain: String,
    /// Cloudflare Access application AUD tag; consumed by the JWT validator.
    pub aud: String,
    /// Cloudflare account id — enables admin-panel allow-list sync when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Cloudflare Access application id — enables allow-list sync when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// DEV ONLY: trust the unverified email header, exclusively on loopback ingress.
    #[serde(default)]
    pub trust_unverified_headers: bool,
}

/// Resolved topology and process settings used by the supervisor.
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// Current access policy settings.
    pub auth: Option<AuthSettings>,
    /// Deprecated admin-network settings.
    pub tailnet: Option<LegacyAdmin>,
    /// Cloudflare Access settings from the main config, if present.
    pub cf_access: Option<CfAccessCfg>,
    /// HTTP and telemetry polling settings.
    pub server: ServerCfg,
    /// Optional explicit history settings.
    pub history: Option<HistoryCfg>,
    /// Optional report narrator configuration.
    pub narrative: Option<NarrativeCfg>,
    /// Optional BMS alert threshold overrides.
    pub alerts: Option<AlertThresholds>,
    /// Optional process-wide owner notifications.
    pub notify: Option<NotifyCfg>,
    /// Configured sites and their device trees.
    pub sites: Vec<Site>,
    /// Devices with no site assignment. The supervisor polls only those that
    /// have a configured real data source.
    pub orphans: Vec<Inverter>,
    /// Named decoding maps used by generic adapters.
    pub models: BTreeMap<String, ModelMap>,
}

impl AppConfig {
    /// Missing `[alerts]` configuration uses the domain's safe BMS defaults.
    pub fn alert_thresholds(&self) -> AlertThresholds {
        self.alerts.clone().unwrap_or_default()
    }
}

/// Decoding map for one inverter model. `registers` drives the Modbus
/// adapter, `topics` drives the MQTT adapter. Add a model = add a table.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelMap {
    /// Modbus register decoders for this model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registers: Vec<RegSpec>,
    /// MQTT topic decoders for this model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<TopicSpec>,
}

/// Decode a single field from Modbus holding registers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegSpec {
    /// standard telemetry field name (e.g. "pv_power_w")
    pub field: String,
    /// Starting holding-register address.
    pub address: u16,
    /// Word width and signedness.
    #[serde(default)]
    pub kind: RegType,
    /// Multiplier applied to the decoded number.
    #[serde(default = "scale_default")]
    pub scale: f64,
}

/// Supported signed and unsigned Modbus register encodings.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegType {
    /// Unsigned single word.
    #[default]
    U16,
    /// Signed single word.
    I16,
    /// Unsigned two-word value, high word first.
    U32, // hi word first
    /// Signed two-word value, high word first.
    I32,
}

impl RegType {
    /// Number of 16-bit registers this type spans.
    pub fn words(self) -> u16 {
        match self {
            RegType::U16 | RegType::I16 => 1,
            RegType::U32 | RegType::I32 => 2,
        }
    }
    /// Decode big-endian register words into a scalar.
    pub fn decode(self, w: &[u16]) -> f64 {
        match self {
            RegType::U16 => w[0] as f64,
            RegType::I16 => w[0] as i16 as f64,
            RegType::U32 => (((w[0] as u32) << 16) | w[1] as u32) as f64,
            RegType::I32 => ((((w[0] as u32) << 16) | w[1] as u32) as i32) as f64,
        }
    }
}

/// Decode a single telemetry field from an MQTT payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicSpec {
    /// Destination telemetry field name.
    pub field: String,
    /// Topic suffix beneath the configured base.
    pub topic: String,
    /// Multiplier for scalar or reduced numeric input.
    #[serde(default = "scale_default")]
    pub scale: f64,
    /// Optional JSON pointer (RFC 6901, e.g. "/bms/soc") for JSON payloads. When
    /// set, the MQTT adapter parses the payload as JSON and extracts this path;
    /// when absent it parses the whole payload as a bare `f64` (legacy path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<String>,
    /// Reduction applied to the pointed value — lets one map turn a per-cell
    /// array into a min/max/count without bespoke code. Default = the scalar.
    #[serde(default, skip_serializing_if = "Agg::is_value")]
    pub agg: Agg,
    /// Optional second JSON pointer; the decoded value is multiplied by the
    /// number there (e.g. battery power = current `times` voltage). Pre-scale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub times: Option<String>,
    /// Added after `scale` (e.g. invert a 0/1 health flag with scale=-1,offset=1).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: f64,
    /// Categorical mapping for string payloads (e.g. status → alert level).
    /// When non-empty the pointed value is treated as a string and looked up
    /// here; `default` (or skip) is used for unknown strings. Bypasses scale.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub map: BTreeMap<String, f64>,
    /// Fallback value for an unknown string when `map` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<f64>,
}

/// How to reduce a pointed JSON value to a scalar. `Value` (default) takes the
/// number/numeric-string/bool as-is; the others operate on numeric/bool arrays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Agg {
    /// Interpret the pointed value as one scalar.
    #[default]
    Value,
    /// Minimum of a numeric array.
    Min,
    /// Maximum of a numeric array.
    Max,
    /// Largest magnitude in a numeric array (sign preserved).
    MaxAbs,
    /// Count of truthy entries (non-zero numbers / `true`).
    CountTruthy,
    /// 1.0 if any entry is truthy, else 0.0.
    AnyTruthy,
}

impl Agg {
    /// Return whether the default scalar operation is selected.
    pub fn is_value(&self) -> bool {
        matches!(self, Agg::Value)
    }
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

fn scale_default() -> f64 {
    1.0
}
fn poll_default() -> u64 {
    1000
}
fn ollama_enabled_default() -> bool {
    true
}
fn is_env_ref(value: &str) -> bool {
    let Some(name) = value
        .strip_prefix("${")
        .and_then(|value| value.strip_suffix('}'))
    else {
        return false;
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_uppercase() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}


/// Sanitised observations only; never consulted by booking or control decisions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderHealth {
    /// Last successful poll time in Unix milliseconds.
    pub last_ok_ms: Option<i64>,
    /// Last failure time in Unix milliseconds.
    pub last_error_ms: Option<i64>,
    /// Sanitized failure category.
    pub last_error: Option<String>,
    /// Number of failures since the last clean poll.
    pub consecutive_failures: u64,
    /// Most recent poll attempt in Unix milliseconds.
    pub last_poll_ms: Option<i64>,
    /// Scheduled poll time in Unix milliseconds.
    pub next_poll_ms: Option<i64>,
}

pub use ProviderHealth as OctopusHealth;

/// Sanitised Access observations. Credentials are never retained.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SignInRecord {
    /// Observation time in Unix milliseconds.
    pub time_ms: i64,
    /// Normalized account identity.
    pub email: String,
    /// Authorization outcome label.
    pub outcome: String,
    /// Observed client address.
    pub ip: String,
    /// Observed client country code.
    pub country: String,
    /// Observed client user agent.
    pub user_agent: String,
    /// Session marker retained internally for deduplication.
    #[serde(skip_serializing)]
    pub session_ms: Option<i64>,
}
/// Most recent observed request from an identified user.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SeenRecord {
    /// Observation time in Unix milliseconds.
    pub time_ms: i64,
    /// Normalized account identity.
    pub email: String,
    /// Observed client address.
    pub ip: String,
    /// Observed client country code.
    pub country: String,
}
/// Persistence for Access decisions and identified user activity.
#[async_trait::async_trait]
pub trait AccessLog: Send + Sync {
    /// Enqueue a sign-in outcome.
    fn record_sign_in(&self, event: SignInRecord);
    /// Enqueue a last-seen observation.
    fn record_seen(&self, seen: SeenRecord);
    /// Read sign-in outcomes in a time window up to the supplied limit.
    async fn sign_ins(&self, from_ms: i64, to_ms: i64, limit: usize) -> Result<Vec<SignInRecord>, String>;
    /// Return last-seen observations for known identities.
    async fn last_seen(&self) -> Result<Vec<SeenRecord>, String>;
}
