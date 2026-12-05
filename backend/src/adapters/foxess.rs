//! Signed FoxESS Cloud Open API adapter for telemetry, settings, and guarded
//! Mode Scheduler writes.
use crate::domain::{FoxessPvSource, IntendedScheduleGroup, Telemetry, WorkMode, resolve_secret};
use crate::ports::{SourceErr, TelemetrySource};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BASE_URL: &str = "https://www.foxesscloud.com";
const REAL_QUERY_PATH: &str = "/op/v1/device/real/query";
const SETTING_GET_PATH: &str = "/op/v0/device/setting/get";
const SCHEDULER_GET_PATH: &str = "/op/v3/device/scheduler/get";
const SCHEDULER_ENABLE_PATH: &str = "/op/v3/device/scheduler/enable";
const SCHEDULER_FLAG_GET_PATH: &str = "/op/v0/device/scheduler/get/flag";
const SCHEDULER_FLAG_SET_PATH: &str = "/op/v1/device/scheduler/set/flag";
const READ_ONLY_PATHS: &[&str] = &[
    SETTING_GET_PATH,
    REAL_QUERY_PATH,
    SCHEDULER_GET_PATH,
    SCHEDULER_FLAG_GET_PATH,
];
/// FoxESS scheduler reads can briefly return the pre-write schedule. Keep the
/// confirmation bounded: this runs only after an explicit scheduler write.
const SCHEDULER_VERIFICATION_ATTEMPTS: usize = 5;
const SCHEDULER_VERIFICATION_RETRY_DELAY: Duration = Duration::from_secs(3);

/// The FoxESS Open API wire boundary. Response-envelope decoding deliberately
/// remains in `FoxessSource`, so test transports exercise production protocol
/// validation as well as scheduler planning.
#[async_trait::async_trait]
pub trait FoxessTransport: Send + Sync {
    /// POST a signed Open API request. Returns (HTTP status, raw response body).
    /// Implementations must not interpret the body; envelope decoding stays in
    /// production code.
    async fn post_raw(&self, path: &str, body: Value) -> anyhow::Result<(u16, String)>;
}

/// The typed, pre-flight error returned by a shadow before it can emit an HTTP
/// request.  The allow-list is intentionally narrower than a list of known
/// writes: an unclassified future endpoint is denied by default.
#[derive(Debug, thiserror::Error)]
#[error("shadow FoxESS write refused before request: {path}")]
pub struct ShadowWriteRefused {
    pub path: String,
}

pub struct ShadowFoxessTransport {
    inner: Arc<dyn FoxessTransport>,
}

impl ShadowFoxessTransport {
    pub fn new(inner: Arc<dyn FoxessTransport>) -> Self { Self { inner } }
}

#[async_trait::async_trait]
impl FoxessTransport for ShadowFoxessTransport {
    async fn post_raw(&self, path: &str, body: Value) -> anyhow::Result<(u16, String)> {
        if !READ_ONLY_PATHS.contains(&path) {
            return Err(ShadowWriteRefused { path: path.to_owned() }.into());
        }
        self.inner.post_raw(path, body).await
    }
}

/// The production FoxESS wire transport. Signing deliberately lives here: its
/// timestamp belongs to the HTTP protocol, not to the scheduler control logic.
pub struct HttpFoxessTransport {
    client: reqwest::Client,
    api_key: String,
}

impl HttpFoxessTransport {
    fn new(api_key: String) -> anyhow::Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder().https_only(true).build()?,
            api_key,
        })
    }
}

#[async_trait::async_trait]
impl FoxessTransport for HttpFoxessTransport {
    async fn post_raw(&self, path: &str, body: Value) -> anyhow::Result<(u16, String)> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .to_string();
        let signature = format!(
            "{:x}",
            md5::compute(format!("{path}\r\n{}\r\n{timestamp}", self.api_key))
        );
        let mut headers = HeaderMap::new();
        headers.insert("token", HeaderValue::from_str(&self.api_key)?);
        headers.insert("timestamp", HeaderValue::from_str(&timestamp)?);
        headers.insert("signature", HeaderValue::from_str(&signature)?);
        headers.insert("lang", HeaderValue::from_static("en"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let response = self
            .client
            .post(format!("{BASE_URL}{path}"))
            .headers(headers)
            .json(&body)
            .send()
            .await?;
        let status = response.status().as_u16();
        let body = response.text().await?;
        Ok((status, body))
    }
}

/// Time used by bounded scheduler read-back verification. A simulator can
/// advance this clock instead of waiting for the production three-second delay.
#[async_trait::async_trait]
pub trait Clock: Send + Sync {
    #[allow(dead_code)] // Read by the forthcoming in-crate simulator clock.
    fn now_ms(&self) -> i64;
    async fn sleep(&self, duration: Duration);
}

pub struct SystemClock;

#[async_trait::async_trait]
impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

pub use crate::ports::{ScheduleGroup as FoxessScheduleGroup, SchedulerSettings as FoxessSettings};
use crate::ports::{
    SchedulerApplyResult, SchedulerCleanupResult, SchedulerControl, SchedulerDeleteError,
    SchedulerMutationResult, SchedulerReceipt, SchedulerUpsertError,
};

impl SchedulerReceipt {
    #[cfg(test)]
    pub(crate) fn matches_group(&self, group: &Value) -> bool {
        group_matches(&self.group, group)
    }
}

pub struct FoxessSource {
    pv_source: FoxessPvSource,
    device_sn: String,
    transport: Arc<dyn FoxessTransport>,
    clock: Arc<dyn Clock>,
}

pub fn build_scheduler_control(source: &crate::domain::DataSource) -> Arc<dyn SchedulerControl> {
    let crate::domain::DataSource::FoxessCloud { device_sn, api_key, .. } = source else {
        unreachable!("FoxESS scheduler registered under the FoxESS source type");
    };
    Arc::new(FoxessSchedulerControl { device_sn: device_sn.clone(), api_key: api_key.clone() })
}

struct FoxessSchedulerControl {
    device_sn: String,
    api_key: String,
}

#[async_trait::async_trait]
impl SchedulerControl for FoxessSchedulerControl {
    async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<Value>> {
        FoxessSource::new(&self.device_sn, &self.api_key)?.read_scheduler_groups().await
    }

    async fn read_live_telemetry(&self) -> anyhow::Result<Telemetry> {
        Ok(FoxessSource::new(&self.device_sn, &self.api_key)?.read_telemetry().await?)
    }

    async fn append_schedule_group_durable(
        &self,
        group: &crate::domain::IntendedScheduleGroup,
        dry_run: bool,
        persist_before_write: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync),
    ) -> anyhow::Result<SchedulerApplyResult> {
        let target = format!("foxess_cloud:{}", self.device_sn);
        let scoped = |receipt: &SchedulerReceipt| {
            SchedulerReceipt::new(receipt.raw_group(), receipt.verified_index, target.clone())
        };
        let result = FoxessSource::append_schedule_group_durable(
            &self.device_sn,
            &self.api_key,
            group,
            dry_run,
            |receipt| persist_before_write(&scoped(receipt)),
        ).await?;
        Ok(match result {
            SchedulerApplyResult::Applied(receipt) => SchedulerApplyResult::Applied(scoped(&receipt)),
            SchedulerApplyResult::AlreadyPresent(receipt) =>
                SchedulerApplyResult::AlreadyPresent(scoped(&receipt)),
            other => other,
        })
    }

    async fn cleanup_schedule_group(&self, receipt: &SchedulerReceipt, dry_run: bool)
        -> anyhow::Result<SchedulerCleanupResult>
    {
        anyhow::ensure!(self.owns_receipt(receipt), "scheduler receipt belongs to a different inverter");
        FoxessSource::cleanup_schedule_group(&self.device_sn, &self.api_key, receipt, dry_run).await
    }

    fn device_sn(&self) -> &str { &self.device_sn }

    fn receipt_target(&self) -> Option<String> { Some(format!("foxess_cloud:{}", self.device_sn)) }

    fn owns_receipt(&self, receipt: &SchedulerReceipt) -> bool {
        receipt.target.is_none() || receipt.target == self.receipt_target()
    }

    fn receipt_matches(&self, receipt: &SchedulerReceipt, group: &Value) -> bool {
        self.owns_receipt(receipt) && group_matches(&receipt.group, group)
    }

    async fn settings(&self) -> anyhow::Result<FoxessSettings> {
        FoxessSource::settings(&self.device_sn, &self.api_key).await
    }

    fn receipt_matches_display(&self, receipt: &Value, group: &FoxessScheduleGroup) -> bool {
        receipt_group_matches(receipt, group)
    }

    async fn set_enabled(&self, enabled: bool, dry_run: bool) -> anyhow::Result<SchedulerMutationResult> {
        FoxessSource::set_scheduler_enabled(&self.device_sn, &self.api_key, enabled, dry_run).await
    }

    async fn delete_group(&self, group: &FoxessScheduleGroup, dry_run: bool) -> Result<SchedulerMutationResult, SchedulerDeleteError> {
        FoxessSource::delete_schedule_group(&self.device_sn, &self.api_key, group, dry_run).await
    }

    async fn upsert_group(&self, original: Option<&FoxessScheduleGroup>, group: &FoxessScheduleGroup, dry_run: bool)
        -> Result<SchedulerMutationResult, SchedulerUpsertError>
    {
        FoxessSource::upsert_schedule_group(&self.device_sn, &self.api_key, original, group, dry_run).await
    }
}

#[async_trait::async_trait]
impl SchedulerControl for FoxessSource {
    async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>> {
        self.read_scheduler_groups().await
    }

    async fn read_live_telemetry(&self) -> anyhow::Result<Telemetry> {
        Ok(self.read_telemetry().await?)
    }

    async fn append_schedule_group_durable(
        &self,
        group: &crate::domain::IntendedScheduleGroup,
        dry_run: bool,
        persist_before_write: &(
             dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync
         ),
    ) -> anyhow::Result<SchedulerApplyResult> {
        self.append_schedule_group_durable_with(group, dry_run, |receipt| {
            persist_before_write(receipt)
        })
        .await
    }

    async fn cleanup_schedule_group(
        &self,
        receipt: &SchedulerReceipt,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerCleanupResult> {
        self.cleanup_schedule_group_with(receipt, dry_run).await
    }

    fn receipt_matches(&self, receipt: &SchedulerReceipt, group: &Value) -> bool {
        self.owns_receipt(receipt) && group_matches(&receipt.group, group)
    }

    fn device_sn(&self) -> &str {
        self.device_sn()
    }
}

#[derive(Deserialize)]
struct Envelope {
    errno: i64,
    msg: String,
    #[serde(default)]
    result: Value,
}

#[derive(Deserialize)]
struct RealReading {
    #[serde(rename = "deviceSN")]
    device_sn: String,
    datas: Vec<RealValue>,
}

#[derive(Deserialize)]
struct RealValue {
    variable: String,
    value: Value,
}

#[derive(Deserialize)]
struct WorkModeResult {
    value: String,
}

#[derive(Deserialize)]
struct SchedulerResult {
    enable: u8,
    #[serde(rename = "maxGroupCount")]
    max_group_count: u32,
    #[serde(default)]
    groups: Vec<Value>,
}

/// The two scheduler endpoints disagree on the JSON type of the same concept:
/// `/op/v3/device/scheduler/get` answers `"enable": 1` (a number) while
/// `/op/v0/device/scheduler/get/flag` answers `"enable": true` (a boolean).
/// Verified against the live API. Modelling this one as `u8` made the whole
/// settings read fail with a 502 the moment the flag call was added.
#[derive(Deserialize)]
struct SchedulerFlagResult {
    enable: bool,
    /// Whether the inverter supports the scheduler at all. Reported by the
    /// flag endpoint; a device answering `false` cannot be scheduled.
    #[serde(default)]
    support: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct SchedulerGroup {
    #[serde(rename = "startHour")]
    start_hour: u8,
    #[serde(rename = "startMinute")]
    start_minute: u8,
    #[serde(rename = "endHour")]
    end_hour: u8,
    #[serde(rename = "endMinute")]
    end_minute: u8,
    #[serde(rename = "workMode")]
    work_mode: String,
    #[serde(rename = "extraParam", default)]
    extra: SchedulerExtra,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct SchedulerExtra {
    #[serde(rename = "fdPwr")]
    force_power_w: Option<f64>,
    #[serde(rename = "fdSoc")]
    target_soc_pct: Option<f64>,
    #[serde(rename = "minSocOnGrid")]
    min_soc_on_grid_pct: Option<f64>,
    #[serde(rename = "maxSoc")]
    max_soc_pct: Option<f64>,
}

#[derive(Debug, Clone)]
struct RawSchedulerGroup {
    raw: Value,
    typed: SchedulerGroup,
}

#[derive(Debug, Clone)]
struct SchedulerSnapshot {
    enabled: bool,
    max_group_count: u32,
    default_filler_group_present: bool,
    groups: Vec<RawSchedulerGroup>,
    extra_template: Map<String, Value>,
}

#[derive(Debug)]
struct SchedulerWritePlan {
    payload: Value,
    expected_groups: Vec<Value>,
    added_group: Option<Value>,
}

#[derive(Debug)]
enum SchedulerCleanupPlan {
    Write(SchedulerWritePlan),
    AlreadyAbsent,
    SkipOwnerEdited,
    Ambiguous,
}

#[derive(Debug)]
enum SchedulerAppendPlan {
    Write(SchedulerWritePlan),
    AlreadyPresent(SchedulerReceipt),
    Conflict(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchedulerWriteDispatch {
    DryRun,
    Sent,
}

impl FoxessSource {
    pub fn new(device_sn: &str, api_key_ref: &str) -> anyhow::Result<Self> {
        let api_key = resolve_secret(api_key_ref);
        if api_key.is_empty() {
            anyhow::bail!("FoxESS API-key reference is unset or empty");
        }
        Ok(Self {
            pv_source: FoxessPvSource::default(),
            device_sn: device_sn.to_owned(),
            transport: if crate::ports::InstanceMode::from_env().is_shadow() {
                Arc::new(ShadowFoxessTransport::new(Arc::new(HttpFoxessTransport::new(api_key)?)))
            } else {
                Arc::new(HttpFoxessTransport::new(api_key)?)
            },
            clock: Arc::new(SystemClock),
        })
    }

    /// Build a source over a caller-supplied transport. Production wrappers
    /// still install `HttpFoxessTransport`; this is the simulator's wire seam.
    #[allow(dead_code)] // The simulator is added in the following phase.
    pub fn with_transport(device_sn: &str, transport: Arc<dyn FoxessTransport>) -> Self {
        Self::with_transport_and_clock(device_sn, transport, Arc::new(SystemClock))
    }

    /// As `with_transport`, with a caller-supplied verification clock.
    #[allow(dead_code)] // The simulator is added in the following phase.
    pub fn with_transport_and_clock(
        device_sn: &str,
        transport: Arc<dyn FoxessTransport>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            pv_source: FoxessPvSource::default(),
            device_sn: device_sn.to_owned(),
            transport,
            clock,
        }
    }

    /// Select solar measurement for either a real or caller-supplied transport.
    pub fn with_pv_source(mut self, pv_source: FoxessPvSource) -> Self {
        self.pv_source = pv_source;
        self
    }

    pub(crate) fn device_sn(&self) -> &str {
        &self.device_sn
    }

    pub async fn settings(device_sn: &str, api_key_ref: &str) -> anyhow::Result<FoxessSettings> {
        Self::new(device_sn, api_key_ref)?.settings_with().await
    }

    pub async fn settings_with(&self) -> anyhow::Result<FoxessSettings> {
        let work: WorkModeResult = self
            .post(
                SETTING_GET_PATH,
                json!({
                    "sn": self.device_sn, "key": "WorkMode"
                }),
            )
            .await?;
        let schedule = self.read_scheduler().await?;
        let scheduler_enabled = self.read_scheduler_flag().await?;
        if scheduler_enabled != schedule.enabled {
            tracing::warn!(
                device_sn = %self.device_sn,
                scheduler_get_enabled = schedule.enabled,
                scheduler_flag_enabled = scheduler_enabled,
                "FoxESS scheduler enable sources disagree; using get/flag as authoritative"
            );
        }
        Ok(FoxessSettings {
            work_mode: work.value,
            // `/scheduler/get/flag` is the dedicated state endpoint and is
            // authoritative when the v3 group-read `enable` field disagrees.
            scheduler_enabled,
            max_group_count: schedule.max_group_count,
            default_filler_group_present: schedule.default_filler_group_present,
            groups: schedule
                .groups
                .into_iter()
                .map(|group| FoxessScheduleGroup {
                    start_hour: group.typed.start_hour,
                    start_minute: group.typed.start_minute,
                    end_hour: group.typed.end_hour,
                    end_minute: group.typed.end_minute,
                    work_mode: group.typed.work_mode,
                    force_power_w: group.typed.extra.force_power_w,
                    target_soc_pct: group.typed.extra.target_soc_pct,
                    min_soc_on_grid_pct: group.typed.extra.min_soc_on_grid_pct,
                    max_soc_pct: group.typed.extra.max_soc_pct,
                    temporary: false,
                })
                .collect(),
        })
    }

    /// Set only the scheduler's global enable flag and verify it through the
    /// dedicated flag read endpoint. Group writes deliberately use a different
    /// endpoint and must never silently re-enable a scheduler the owner disabled.
    pub async fn set_scheduler_enabled(
        device_sn: &str,
        api_key_ref: &str,
        enabled: bool,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerMutationResult> {
        Self::new(device_sn, api_key_ref)?
            .set_scheduler_enabled_with(enabled, dry_run)
            .await
    }

    pub async fn set_scheduler_enabled_with(
        &self,
        enabled: bool,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerMutationResult> {
        if dry_run {
            tracing::info!(
                device_sn = %self.device_sn,
                enabled,
                "FoxESS scheduler flag dry run; no request sent"
            );
            return Ok(SchedulerMutationResult::DryRun);
        }
        self.write_scheduler_flag(enabled, dry_run).await?;
        let actual = self.read_scheduler_flag().await?;
        if actual != enabled {
            anyhow::bail!(
                "FoxESS scheduler flag verification failed: requested {enabled}, read back {actual}"
            );
        }
        Ok(SchedulerMutationResult::Applied)
    }

    /// Delete the one current group whose displayed content exactly matches
    /// `group`. The current scheduler is read immediately before matching, so
    /// a reordered schedule cannot turn a stale array index into the wrong deletion.
    pub async fn delete_schedule_group(
        device_sn: &str,
        api_key_ref: &str,
        group: &FoxessScheduleGroup,
        dry_run: bool,
    ) -> Result<SchedulerMutationResult, SchedulerDeleteError> {
        Self::new(device_sn, api_key_ref)?
            .delete_schedule_group_with(group, dry_run)
            .await
    }

    pub async fn delete_schedule_group_with(
        &self,
        group: &FoxessScheduleGroup,
        dry_run: bool,
    ) -> Result<SchedulerMutationResult, SchedulerDeleteError> {
        if dry_run {
            tracing::info!(
                device_sn = %self.device_sn,
                ?group,
                "FoxESS scheduler delete dry run; no request sent"
            );
            return Ok(SchedulerMutationResult::DryRun);
        }
        let before = self.read_scheduler().await?;
        let plan =
            plan_delete(&self.device_sn, &before, group).map_err(SchedulerDeleteError::Rejected)?;
        log_filler_group_removal(&self.device_sn, &before, dry_run);
        self.write_scheduler_payload(&plan.payload, dry_run).await?;

        self.verify_scheduler_write(&plan.expected_groups, "delete")
            .await?;
        // An empty groups payload is intentional when this was the last group.
        // It does not disable the scheduler: only set_scheduler_enabled may do that.
        Ok(SchedulerMutationResult::Applied)
    }

    /// Create a group, or replace one exact displayed group. Matching by
    /// content rather than index prevents a concurrent reorder deleting the
    /// wrong daily-recurring instruction.
    pub async fn upsert_schedule_group(
        device_sn: &str,
        api_key_ref: &str,
        original: Option<&FoxessScheduleGroup>,
        replacement: &FoxessScheduleGroup,
        dry_run: bool,
    ) -> Result<SchedulerMutationResult, SchedulerUpsertError> {
        Self::new(device_sn, api_key_ref)?
            .upsert_schedule_group_with(original, replacement, dry_run)
            .await
    }

    pub async fn upsert_schedule_group_with(
        &self,
        original: Option<&FoxessScheduleGroup>,
        replacement: &FoxessScheduleGroup,
        dry_run: bool,
    ) -> Result<SchedulerMutationResult, SchedulerUpsertError> {
        if dry_run {
            tracing::info!(
                device_sn = %self.device_sn,
                ?original,
                ?replacement,
                "FoxESS scheduler upsert dry run; no request sent"
            );
            return Ok(SchedulerMutationResult::DryRun);
        }
        let before = self.read_scheduler().await?;
        let plan = plan_upsert(&self.device_sn, &before, original, replacement)
            .map_err(SchedulerUpsertError::Rejected)?;
        log_filler_group_removal(&self.device_sn, &before, dry_run);
        self.write_scheduler_payload(&plan.payload, dry_run).await?;
        self.verify_scheduler_write(&plan.expected_groups, "upsert")
            .await?;
        Ok(SchedulerMutationResult::Applied)
    }

    /// Append a group while durably recording the cleanup receipt immediately
    /// before the guarded write. If the process stops after FoxESS accepts the
    /// request but before verification returns, cleanup can still identify the
    /// exact raw group. A post-write receipt is returned with FoxESS' verified
    /// index and should replace the provisional one.
    pub async fn append_schedule_group_durable<F>(
        device_sn: &str,
        api_key_ref: &str,
        group: &IntendedScheduleGroup,
        dry_run: bool,
        persist_before_write: F,
    ) -> anyhow::Result<SchedulerApplyResult>
    where
        F: FnOnce(&SchedulerReceipt) -> anyhow::Result<()>,
    {
        Self::new(device_sn, api_key_ref)?
            .append_schedule_group_durable_with(group, dry_run, persist_before_write)
            .await
    }

    pub async fn append_schedule_group_durable_with<F>(
        &self,
        group: &IntendedScheduleGroup,
        dry_run: bool,
        persist_before_write: F,
    ) -> anyhow::Result<SchedulerApplyResult>
    where
        F: FnOnce(&SchedulerReceipt) -> anyhow::Result<()>,
    {
        if dry_run {
            tracing::info!(
                device_sn = %self.device_sn,
                ?group,
                "FoxESS scheduler append dry run; no request sent"
            );
            return Ok(SchedulerApplyResult::DryRun);
        }
        let before = self.read_scheduler().await?;
        let plan = plan_append(&self.device_sn, &before, group).map_err(anyhow::Error::msg)?;
        let SchedulerAppendPlan::Write(plan) = plan else {
            return Ok(match plan {
                SchedulerAppendPlan::AlreadyPresent(receipt) => {
                    SchedulerApplyResult::AlreadyPresent(receipt)
                }
                SchedulerAppendPlan::Conflict(message) => {
                    SchedulerApplyResult::Conflict { message }
                }
                SchedulerAppendPlan::Write(_) => unreachable!("matched above"),
            });
        };
        let added = plan
            .added_group
            .clone()
            .expect("append plans always contain the added group");
        log_filler_group_removal(&self.device_sn, &before, dry_run);
        let provisional_receipt = SchedulerReceipt {
            target: None,
            group: added.clone(),
            verified_index: plan.expected_groups.len().saturating_sub(1),
        };
        self.write_scheduler_payload_after(&plan.payload, dry_run, || {
            persist_before_write(&provisional_receipt)
        })
        .await?;

        let after = self
            .verify_scheduler_write(&plan.expected_groups, "append")
            .await?;
        let Some(verified_index) = after
            .groups
            .iter()
            .position(|group| group_matches(&added, &group.raw))
        else {
            anyhow::bail!(
                "FoxESS scheduler verification failed: the added group was not present after write"
            );
        };
        Ok(SchedulerApplyResult::Applied(SchedulerReceipt {
            target: None,
            group: after.groups[verified_index].raw.clone(),
            verified_index,
        }))
    }

    /// Remove only the semantic post-write entry identified by `receipt`.
    /// Array order and number formatting are FoxESS presentation details, not
    /// ownership evidence; a real owner edit still ends our ownership.
    pub async fn cleanup_schedule_group(
        device_sn: &str,
        api_key_ref: &str,
        receipt: &SchedulerReceipt,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerCleanupResult> {
        Self::new(device_sn, api_key_ref)?
            .cleanup_schedule_group_with(receipt, dry_run)
            .await
    }

    pub async fn cleanup_schedule_group_with(
        &self,
        receipt: &SchedulerReceipt,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerCleanupResult> {
        if dry_run {
            tracing::info!(
                device_sn = %self.device_sn,
                "FoxESS scheduler cleanup dry run; no request sent"
            );
            return Ok(SchedulerCleanupResult::DryRun);
        }
        let before = self.read_scheduler().await?;
        let plan = match plan_cleanup(&self.device_sn, &before, receipt) {
            SchedulerCleanupPlan::Write(plan) => plan,
            SchedulerCleanupPlan::AlreadyAbsent => {
                return Ok(SchedulerCleanupResult::AlreadyAbsent);
            }
            SchedulerCleanupPlan::SkipOwnerEdited => {
                return Ok(SchedulerCleanupResult::SkippedOwnerEdited);
            }
            SchedulerCleanupPlan::Ambiguous => {
                tracing::warn!(device_sn = %self.device_sn, "FoxESS scheduler cleanup skipped: receipt matches more than one group");
                return Ok(SchedulerCleanupResult::Ambiguous);
            }
        };

        self.write_scheduler_payload(&plan.payload, dry_run).await?;
        self.verify_scheduler_write(&plan.expected_groups, "cleanup")
            .await?;
        Ok(SchedulerCleanupResult::Removed)
    }

    async fn verify_scheduler_write(
        &self,
        expected_groups: &[Value],
        operation: &'static str,
    ) -> anyhow::Result<SchedulerSnapshot> {
        verify_scheduler_write_with_retry(
            expected_groups,
            || self.read_scheduler(),
            |duration| self.clock.sleep(duration),
        )
        .await
        .map_err(|error| {
            tracing::error!(
                device_sn = %self.device_sn,
                operation,
                error = %error,
                "FoxESS scheduler write could not be confirmed"
            );
            error
        })
    }

    /// One raw, read-only scheduler observation for third-party group monitoring. It
    /// deliberately remains separate from every mutating scheduler operation.
    pub async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<Value>> {
        Ok(raw_groups(&self.read_scheduler().await?))
    }

    async fn read_scheduler(&self) -> anyhow::Result<SchedulerSnapshot> {
        let result: SchedulerResult = self
            .post(
                SCHEDULER_GET_PATH,
                json!({
                    "deviceSN": self.device_sn
                }),
            )
            .await?;
        SchedulerSnapshot::from_result(result)
    }

    async fn read_scheduler_flag(&self) -> anyhow::Result<bool> {
        let result: SchedulerFlagResult = self
            .post(
                SCHEDULER_FLAG_GET_PATH,
                json!({
                    "deviceSN": self.device_sn
                }),
            )
            .await?;
        if !result.support {
            anyhow::bail!(
                "FoxESS device {} does not support the scheduler",
                self.device_sn
            );
        }
        Ok(result.enable)
    }

    /// This uses the same low-level dry-run boundary as group writes: the
    /// state-changing POST remains directly behind the safety check.
    async fn write_scheduler_flag(
        &self,
        enabled: bool,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerWriteDispatch> {
        if dry_run {
            tracing::info!(enabled, "FoxESS scheduler flag dry run; no request sent");
            return Ok(SchedulerWriteDispatch::DryRun);
        }
        let _: Value = self
            .post(
                SCHEDULER_FLAG_SET_PATH,
                json!({
                    "deviceSN": self.device_sn,
                    "enable": u8::from(enabled),
                }),
            )
            .await?;
        Ok(SchedulerWriteDispatch::Sent)
    }

    /// The dry-run check lives directly beside the only call to the scheduler
    /// write endpoint, so higher-level callers cannot accidentally bypass it.
    async fn write_scheduler_payload(
        &self,
        payload: &Value,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerWriteDispatch> {
        self.write_scheduler_payload_after(payload, dry_run, || Ok(()))
            .await
    }

    /// Keep the dry-run gate directly beside the only scheduler HTTP write.
    /// `before_write` persists ownership evidence after that gate and before
    /// dispatch, closing the crash window for receipt-bound cleanup.
    async fn write_scheduler_payload_after<F>(
        &self,
        payload: &Value,
        dry_run: bool,
        before_write: F,
    ) -> anyhow::Result<SchedulerWriteDispatch>
    where
        F: FnOnce() -> anyhow::Result<()>,
    {
        let exact_payload = serde_json::to_string(payload)?;
        if dry_run {
            tracing::info!(payload = %exact_payload, "FoxESS scheduler dry run; no request sent");
            return Ok(SchedulerWriteDispatch::DryRun);
        }
        before_write()?;
        let _: Value = self.post(SCHEDULER_ENABLE_PATH, payload.clone()).await?;
        Ok(SchedulerWriteDispatch::Sent)
    }

    async fn post<T: DeserializeOwned>(&self, path: &str, body: Value) -> anyhow::Result<T> {
        let (status, body) = self.transport.post_raw(path, body).await?;
        if !(200..300).contains(&status) {
            anyhow::bail!("FoxESS API {status}: {body}");
        }
        decode_envelope(&body)
    }
}

fn decode_envelope<T: DeserializeOwned>(body: &str) -> anyhow::Result<T> {
    let response: Envelope = serde_json::from_str(body)
        .map_err(|error| anyhow::anyhow!("invalid FoxESS API response: {error}"))?;
    if response.errno != 0 {
        anyhow::bail!("FoxESS API error {}: {}", response.errno, response.msg);
    }
    serde_json::from_value(response.result)
        .map_err(|error| anyhow::anyhow!("invalid FoxESS API result: {error}"))
}

impl SchedulerSnapshot {
    fn from_result(result: SchedulerResult) -> anyhow::Result<Self> {
        let mut groups = Vec::new();
        let mut filler_extra = None;
        let mut default_filler_group_present = false;
        for raw in result.groups {
            let typed: SchedulerGroup = serde_json::from_value(raw.clone())
                .map_err(|error| anyhow::anyhow!("invalid FoxESS scheduler group: {error}"))?;
            if is_filler_group(&typed) {
                default_filler_group_present = true;
                if filler_extra.is_none() {
                    filler_extra = extra_param(&raw).cloned();
                }
                continue;
            }
            groups.push(RawSchedulerGroup { raw, typed });
        }
        let extra_template = filler_extra
            .or_else(|| {
                groups
                    .iter()
                    .find_map(|group| extra_param(&group.raw).cloned())
            })
            .unwrap_or_default();
        Ok(Self {
            enabled: result.enable != 0,
            max_group_count: result.max_group_count,
            default_filler_group_present,
            groups,
            extra_template,
        })
    }
}

fn is_filler_group(group: &SchedulerGroup) -> bool {
    (
        group.start_hour,
        group.start_minute,
        group.end_hour,
        group.end_minute,
    ) == (0, 0, 23, 59)
}

fn extra_param(group: &Value) -> Option<&Map<String, Value>> {
    group.get("extraParam")?.as_object()
}

fn raw_groups(snapshot: &SchedulerSnapshot) -> Vec<Value> {
    snapshot
        .groups
        .iter()
        .map(|group| group.raw.clone())
        .collect()
}

/// Confirm a scheduler write without assuming FoxESS is read-after-write
/// consistent. The caller supplies the delay so tests can exercise retries
/// without waiting on wall-clock seconds.
async fn verify_scheduler_write_with_retry<Read, ReadFuture, Delay, DelayFuture>(
    expected_groups: &[Value],
    mut read_scheduler: Read,
    mut delay: Delay,
) -> anyhow::Result<SchedulerSnapshot>
where
    Read: FnMut() -> ReadFuture,
    ReadFuture: Future<Output = anyhow::Result<SchedulerSnapshot>>,
    Delay: FnMut(Duration) -> DelayFuture,
    DelayFuture: Future<Output = ()>,
{
    let mut final_difference = None;
    let mut final_read_error = None;

    for attempt in 1..=SCHEDULER_VERIFICATION_ATTEMPTS {
        match read_scheduler().await {
            Ok(snapshot) => match verify_group_set(expected_groups, &raw_groups(&snapshot)) {
                Ok(()) => return Ok(snapshot),
                Err(difference) => final_difference = Some(difference),
            },
            Err(error) => final_read_error = Some(error),
        }

        if attempt < SCHEDULER_VERIFICATION_ATTEMPTS {
            delay(SCHEDULER_VERIFICATION_RETRY_DELAY).await;
        }
    }

    if let Some(difference) = final_difference {
        anyhow::bail!(
            "FoxESS scheduler write could not be confirmed after {SCHEDULER_VERIFICATION_ATTEMPTS} read-back attempts: {difference}"
        );
    }
    let error = final_read_error.expect("at least one scheduler verification read was attempted");
    anyhow::bail!(
        "FoxESS scheduler write could not be confirmed after {SCHEDULER_VERIFICATION_ATTEMPTS} read-back attempts: {error}"
    );
}

fn plan_append(
    device_sn: &str,
    snapshot: &SchedulerSnapshot,
    intended: &IntendedScheduleGroup,
) -> Result<SchedulerAppendPlan, String> {
    let start = window_start(intended.start_hour, intended.start_minute)?;
    let end = window_end_exclusive(intended.end_hour, intended.end_minute)?;
    if start >= end {
        return Err(format!(
            "FoxESS scheduler period {:02}:{:02}-{:02}:{:02} is empty or crosses midnight",
            intended.start_hour, intended.start_minute, intended.end_hour, intended.end_minute
        ));
    }
    let added_group = build_group(intended, &snapshot.extra_template);
    for existing in &snapshot.groups {
        let existing_start = window_start(existing.typed.start_hour, existing.typed.start_minute)?;
        let existing_end =
            window_end_exclusive(existing.typed.end_hour, existing.typed.end_minute)?;
        if existing_start >= existing_end {
            return Err(format!(
                "existing FoxESS scheduler period {:02}:{:02}-{:02}:{:02} is empty or crosses midnight",
                existing.typed.start_hour,
                existing.typed.start_minute,
                existing.typed.end_hour,
                existing.typed.end_minute
            ));
        }
        if start < existing_end && existing_start < end {
            if group_matches_intended(existing, intended) {
                return Ok(SchedulerAppendPlan::AlreadyPresent(SchedulerReceipt {
                    target: None,
                    group: existing.raw.clone(),
                    verified_index: snapshot
                        .groups
                        .iter()
                        .position(|candidate| candidate.raw == existing.raw)
                        .expect("existing group belongs to snapshot"),
                }));
            }
            return Ok(SchedulerAppendPlan::Conflict(format!(
                "FoxESS scheduler period {:02}:{:02}-{:02}:{:02} overlaps existing {} period {:02}:{:02}-{:02}:{:02}",
                intended.start_hour,
                intended.start_minute,
                intended.end_hour,
                intended.end_minute,
                existing.typed.work_mode,
                existing.typed.start_hour,
                existing.typed.start_minute,
                existing.typed.end_hour,
                existing.typed.end_minute
            )));
        }
    }
    if snapshot.groups.len().saturating_add(1) > snapshot.max_group_count as usize {
        return Err(format!(
            "FoxESS scheduler maxGroupCount {} would be exceeded by adding group {}",
            snapshot.max_group_count,
            snapshot.groups.len() + 1
        ));
    }

    let mut expected_groups = raw_groups(snapshot);
    expected_groups.push(added_group.clone());
    Ok(SchedulerAppendPlan::Write(SchedulerWritePlan {
        payload: scheduler_payload(device_sn, &expected_groups),
        expected_groups,
        added_group: Some(added_group),
    }))
}

/// Semantic identity for a requested automation group. FoxESS can add or omit
/// opaque `extraParam` defaults between reads, so compare the schedule fields
/// and every policy-controlled numeric field after serde has normalised their
/// number formats. The comparison follows the same rule as read-back matching:
/// device-added fields cannot turn an identical group into a conflict.
fn group_matches_intended(existing: &RawSchedulerGroup, intended: &IntendedScheduleGroup) -> bool {
    let extra = &existing.typed.extra;
    existing.typed.start_hour == intended.start_hour
        && existing.typed.start_minute == intended.start_minute
        && existing.typed.end_hour == intended.end_hour
        && existing.typed.end_minute == intended.end_minute
        && existing.typed.work_mode == work_mode_name(intended.work_mode)
        && optional_number_matches(extra.force_power_w, intended.fd_pwr)
        && optional_number_matches(extra.target_soc_pct, intended.fd_soc)
        && optional_number_matches(extra.min_soc_on_grid_pct, intended.min_soc_on_grid)
        && optional_number_matches(extra.max_soc_pct, intended.max_soc)
}

fn optional_number_matches(actual: Option<f64>, expected: Option<f64>) -> bool {
    match expected {
        Some(expected) => actual.is_some_and(|actual| actual == expected),
        None => true,
    }
}

fn plan_cleanup(
    device_sn: &str,
    snapshot: &SchedulerSnapshot,
    receipt: &SchedulerReceipt,
) -> SchedulerCleanupPlan {
    let exact_at_index = snapshot
        .groups
        .get(receipt.verified_index)
        .is_some_and(|current| current.raw == receipt.group);
    let semantic_matches = snapshot
        .groups
        .iter()
        .enumerate()
        .filter_map(|(index, current)| group_matches(&receipt.group, &current.raw).then_some(index))
        .collect::<Vec<_>>();
    let index = match semantic_matches.as_slice() {
        [index] => *index,
        [] if exact_at_index => receipt.verified_index,
        [] => {
            let receipt_window =
                serde_json::from_value::<SchedulerGroup>(receipt.group.clone()).ok();
            let same_window_changed = receipt_window.is_some_and(|receipt_group| {
                snapshot.groups.iter().any(|current| {
                    current.typed.start_hour == receipt_group.start_hour
                        && current.typed.start_minute == receipt_group.start_minute
                        && current.typed.end_hour == receipt_group.end_hour
                        && current.typed.end_minute == receipt_group.end_minute
                })
            });
            return if same_window_changed {
                SchedulerCleanupPlan::SkipOwnerEdited
            } else {
                SchedulerCleanupPlan::AlreadyAbsent
            };
        }
        _ => return SchedulerCleanupPlan::Ambiguous,
    };

    let mut expected_groups = raw_groups(snapshot);
    expected_groups.remove(index);
    SchedulerCleanupPlan::Write(SchedulerWritePlan {
        payload: scheduler_payload(device_sn, &expected_groups),
        expected_groups,
        added_group: None,
    })
}

fn plan_delete(
    device_sn: &str,
    snapshot: &SchedulerSnapshot,
    requested: &FoxessScheduleGroup,
) -> Result<SchedulerWritePlan, String> {
    let matches = snapshot
        .groups
        .iter()
        .enumerate()
        .filter_map(|(index, group)| (group.public_group() == *requested).then_some(index))
        .collect::<Vec<_>>();
    let index = match matches.as_slice() {
        [] => {
            return Err(format!(
                "scheduler group {} was not found; the schedule may have changed",
                group_description(requested)
            ));
        }
        [index] => *index,
        _ => {
            return Err(format!(
                "scheduler group {} matched more than once; refusing an ambiguous deletion",
                group_description(requested)
            ));
        }
    };

    let mut expected_groups = raw_groups(snapshot);
    expected_groups.remove(index);
    Ok(SchedulerWritePlan {
        payload: scheduler_payload(device_sn, &expected_groups),
        expected_groups,
        added_group: None,
    })
}

/// Validate a dashboard group without I/O. These are documented FoxESS API
/// ranges, not device limits: `/op/v1/device/detail` and
/// `/op/v0/device/detail` both return errno 40257 for `sn` and `deviceSN`, so
/// there is no trustworthy per-device ceiling to query.
pub fn validate_schedule_group(group: &FoxessScheduleGroup) -> Result<(), String> {
    validate_u8("start_hour", group.start_hour, 23)?;
    validate_u8("end_hour", group.end_hour, 23)?;
    validate_u8("start_minute", group.start_minute, 59)?;
    validate_u8("end_minute", group.end_minute, 59)?;
    if window_start(group.start_hour, group.start_minute)?
        >= window_end(group.end_hour, group.end_minute)?
    {
        return Err("start must be before end; midnight-crossing groups are not supported".into());
    }
    if !matches!(
        group.work_mode.as_str(),
        "SelfUse" | "Feedin" | "Backup" | "ForceCharge" | "ForceDischarge"
    ) {
        return Err(
            "work_mode must be one of SelfUse|Feedin|Backup|ForceCharge|ForceDischarge".into(),
        );
    }
    validate_optional_number("fd_pwr", group.force_power_w, 0.0, 30_000.0)?;
    validate_optional_number("fd_soc", group.target_soc_pct, 10.0, 100.0)?;
    validate_optional_number("min_soc_on_grid", group.min_soc_on_grid_pct, 10.0, 100.0)?;
    validate_optional_number("max_soc", group.max_soc_pct, 10.0, 100.0)?;
    if let (Some(min), Some(max)) = (group.min_soc_on_grid_pct, group.max_soc_pct) {
        if min > max {
            return Err(format!(
                "max_soc ({max}) must be at least min_soc_on_grid ({min})"
            ));
        }
    }
    if let (Some(target), Some(max)) = (group.target_soc_pct, group.max_soc_pct) {
        if target > max {
            return Err(format!(
                "max_soc ({max}) must be at least fd_soc ({target})"
            ));
        }
    }
    Ok(())
}

fn validate_u8(field: &str, value: u8, maximum: u8) -> Result<(), String> {
    if value > maximum {
        return Err(format!("{field} must be between 0 and {maximum}"));
    }
    Ok(())
}

fn validate_optional_number(
    field: &str,
    value: Option<f64>,
    minimum: f64,
    maximum: f64,
) -> Result<(), String> {
    if let Some(value) = value {
        if !value.is_finite() || !(minimum..=maximum).contains(&value) {
            return Err(format!("{field} must be between {minimum} and {maximum}"));
        }
    }
    Ok(())
}

fn plan_upsert(
    device_sn: &str,
    snapshot: &SchedulerSnapshot,
    original: Option<&FoxessScheduleGroup>,
    replacement: &FoxessScheduleGroup,
) -> Result<SchedulerWritePlan, String> {
    validate_schedule_group(replacement)?;
    if snapshot.groups.len() > snapshot.max_group_count as usize {
        return Err(format!(
            "total groups {} exceeds maxGroupCount {}",
            snapshot.groups.len(),
            snapshot.max_group_count
        ));
    }
    let replacement_index = match original {
        None => {
            if snapshot.groups.len().saturating_add(1) > snapshot.max_group_count as usize {
                return Err(format!(
                    "total groups {} would exceed maxGroupCount {}",
                    snapshot.groups.len() + 1,
                    snapshot.max_group_count
                ));
            }
            None
        }
        Some(original) => {
            let matches = snapshot
                .groups
                .iter()
                .enumerate()
                .filter_map(|(index, group)| (group.public_group() == *original).then_some(index))
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [] => {
                    return Err(format!(
                        "scheduler group {} was not found; the schedule may have changed",
                        group_description(original)
                    ));
                }
                [index] => Some(*index),
                _ => {
                    return Err(format!(
                        "scheduler group {} matched more than once; refusing an ambiguous edit",
                        group_description(original)
                    ));
                }
            }
        }
    };

    let start = window_start(replacement.start_hour, replacement.start_minute)?;
    let end = window_end_exclusive(replacement.end_hour, replacement.end_minute)?;
    for (index, existing) in snapshot.groups.iter().enumerate() {
        if Some(index) == replacement_index {
            continue;
        }
        let existing_start = window_start(existing.typed.start_hour, existing.typed.start_minute)?;
        let existing_end =
            window_end_exclusive(existing.typed.end_hour, existing.typed.end_minute)?;
        if existing_start >= existing_end {
            return Err(format!(
                "existing FoxESS scheduler period {:02}:{:02}-{:02}:{:02} is empty or crosses midnight",
                existing.typed.start_hour,
                existing.typed.start_minute,
                existing.typed.end_hour,
                existing.typed.end_minute
            ));
        }
        if start < existing_end && existing_start < end {
            return Err(format!(
                "scheduler group overlaps existing {} period {:02}:{:02}-{:02}:{:02}",
                existing.typed.work_mode,
                existing.typed.start_hour,
                existing.typed.start_minute,
                existing.typed.end_hour,
                existing.typed.end_minute
            ));
        }
    }

    let replacement_raw = match replacement_index {
        Some(index) => replace_group(&snapshot.groups[index].raw, replacement),
        None => build_manual_group(replacement, &snapshot.extra_template),
    };
    let mut expected_groups = raw_groups(snapshot);
    if let Some(index) = replacement_index {
        expected_groups[index] = replacement_raw;
    } else {
        expected_groups.push(replacement_raw);
    }
    Ok(SchedulerWritePlan {
        payload: scheduler_payload(device_sn, &expected_groups),
        expected_groups,
        added_group: None,
    })
}

impl RawSchedulerGroup {
    fn public_group(&self) -> FoxessScheduleGroup {
        FoxessScheduleGroup {
            start_hour: self.typed.start_hour,
            start_minute: self.typed.start_minute,
            end_hour: self.typed.end_hour,
            end_minute: self.typed.end_minute,
            work_mode: self.typed.work_mode.clone(),
            force_power_w: self.typed.extra.force_power_w,
            target_soc_pct: self.typed.extra.target_soc_pct,
            min_soc_on_grid_pct: self.typed.extra.min_soc_on_grid_pct,
            max_soc_pct: self.typed.extra.max_soc_pct,
            temporary: false,
        }
    }
}

/// UI-only projection of an exact receipt. The raw receipt remains the sole
/// authority for cleanup; this merely decorates a displayed row for the owner.
pub fn receipt_group_matches(receipt_group: &Value, displayed: &FoxessScheduleGroup) -> bool {
    serde_json::from_value::<SchedulerGroup>(receipt_group.clone())
        .map(|group| RawSchedulerGroup {
            raw: receipt_group.clone(),
            typed: group,
        })
        .map(|group| group.public_group() == *displayed)
        .unwrap_or(false)
}

fn group_description(group: &FoxessScheduleGroup) -> String {
    format!(
        "{:02}:{:02}-{:02}:{:02} {}",
        group.start_hour, group.start_minute, group.end_hour, group.end_minute, group.work_mode
    )
}

fn build_group(intended: &IntendedScheduleGroup, template: &Map<String, Value>) -> Value {
    let mut extra = template.clone();
    set_optional_number(&mut extra, "fdSoc", intended.fd_soc);
    set_optional_number(&mut extra, "fdPwr", intended.fd_pwr);
    set_optional_number(&mut extra, "minSocOnGrid", intended.min_soc_on_grid);
    set_optional_number(&mut extra, "maxSoc", intended.max_soc);
    json!({
        "startHour": intended.start_hour,
        "startMinute": intended.start_minute,
        "endHour": intended.end_hour,
        "endMinute": intended.end_minute,
        "workMode": work_mode_name(intended.work_mode),
        "extraParam": extra,
    })
}

fn build_manual_group(group: &FoxessScheduleGroup, template: &Map<String, Value>) -> Value {
    let mut extra = template.clone();
    replace_optional_number(&mut extra, "fdSoc", group.target_soc_pct);
    replace_optional_number(&mut extra, "fdPwr", group.force_power_w);
    replace_optional_number(&mut extra, "minSocOnGrid", group.min_soc_on_grid_pct);
    replace_optional_number(&mut extra, "maxSoc", group.max_soc_pct);
    json!({
        "startHour": group.start_hour,
        "startMinute": group.start_minute,
        "endHour": group.end_hour,
        "endMinute": group.end_minute,
        "workMode": group.work_mode,
        "extraParam": extra,
    })
}

fn replace_group(original: &Value, replacement: &FoxessScheduleGroup) -> Value {
    let mut raw = original.clone();
    let object = raw
        .as_object_mut()
        .expect("a decoded scheduler group must remain an object");
    object.insert("startHour".into(), json!(replacement.start_hour));
    object.insert("startMinute".into(), json!(replacement.start_minute));
    object.insert("endHour".into(), json!(replacement.end_hour));
    object.insert("endMinute".into(), json!(replacement.end_minute));
    object.insert("workMode".into(), json!(replacement.work_mode));
    let extra = object
        .entry("extraParam")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .expect("a decoded extraParam must remain an object");
    replace_optional_number(extra, "fdSoc", replacement.target_soc_pct);
    replace_optional_number(extra, "fdPwr", replacement.force_power_w);
    replace_optional_number(extra, "minSocOnGrid", replacement.min_soc_on_grid_pct);
    replace_optional_number(extra, "maxSoc", replacement.max_soc_pct);
    raw
}

fn set_optional_number(extra: &mut Map<String, Value>, key: &str, value: Option<f64>) {
    if let Some(value) = value {
        extra.insert(key.into(), json!(value));
    }
}

fn replace_optional_number(extra: &mut Map<String, Value>, key: &str, value: Option<f64>) {
    match value {
        Some(value) => {
            extra.insert(key.into(), json!(value));
        }
        None => {
            extra.remove(key);
        }
    }
}

fn work_mode_name(mode: WorkMode) -> &'static str {
    match mode {
        WorkMode::SelfUse => "SelfUse",
        WorkMode::Feedin => "Feedin",
        WorkMode::Backup => "Backup",
        WorkMode::ForceCharge => "ForceCharge",
        WorkMode::ForceDischarge => "ForceDischarge",
    }
}

fn scheduler_payload(device_sn: &str, groups: &[Value]) -> Value {
    json!({
        "deviceSN": device_sn,
        "groups": groups,
    })
}

fn window_start(hour: u8, minute: u8) -> Result<u16, String> {
    window_minutes(hour, minute, "start")
}

fn window_end(hour: u8, minute: u8) -> Result<u16, String> {
    window_minutes(hour, minute, "end")
}

fn window_end_exclusive(hour: u8, minute: u8) -> Result<u16, String> {
    // FoxESS end minutes are inclusive: 00:00–23:59 is its full-day default.
    // Scheduling overlap math instead needs the exclusive upper bound, while
    // dashboard validation intentionally preserves its established rule that
    // equal start/end wire times are rejected.
    window_end(hour, minute).map(|inclusive| inclusive + 1)
}

fn window_minutes(hour: u8, minute: u8, endpoint: &str) -> Result<u16, String> {
    if hour > 23 || minute > 59 {
        return Err(format!(
            "FoxESS scheduler {endpoint} time {hour:02}:{minute:02} is invalid"
        ));
    }
    Ok(u16::from(hour) * 60 + u16::from(minute))
}

fn log_filler_group_removal(device_sn: &str, snapshot: &SchedulerSnapshot, dry_run: bool) {
    if snapshot.default_filler_group_present && !dry_run {
        tracing::warn!(
            device_sn,
            "FoxESS scheduler write will remove the device default 00:00-23:59 filler group"
        );
    }
}

/// The scheduler read-back is a semantic contract, not a byte-for-byte echo.
/// FoxESS normalises number tokens and can add defaults to `extraParam`. Every
/// field sent in an expected group must be returned unchanged (numbers compare
/// as numbers), while device-added fields are intentionally ignored.
fn verify_group_set(expected: &[Value], actual: &[Value]) -> Result<(), String> {
    if expected.len() != actual.len() {
        return Err(format!(
            "expected {} groups but FoxESS read back {}",
            expected.len(),
            actual.len()
        ));
    }
    let mut matched = vec![false; actual.len()];
    for (expected_index, expected_group) in expected.iter().enumerate() {
        let index = actual.iter().enumerate().position(|(index, actual_group)| {
            !matched[index] && group_matches(expected_group, actual_group)
        });
        let Some(index) = index else {
            let actual_group = actual
                .iter()
                .enumerate()
                .find(|(index, _)| !matched[*index])
                .map(|(_, group)| group);
            let difference = actual_group
                .and_then(|group| group_difference(expected_group, group, "group"))
                .unwrap_or_else(|| "group is missing".into());
            return Err(format!(
                "group {expected_index} did not match read-back: {difference}; expected={expected_group}; actual={}",
                actual_group.map_or_else(|| "<missing>".into(), Value::to_string)
            ));
        };
        matched[index] = true;
    }
    Ok(())
}

fn group_matches(expected: &Value, actual: &Value) -> bool {
    group_difference(expected, actual, "group").is_none()
}

fn group_difference(expected: &Value, actual: &Value, path: &str) -> Option<String> {
    match (expected, actual) {
        (Value::Number(expected), Value::Number(actual)) => {
            if expected.as_f64() == actual.as_f64() {
                None
            } else {
                Some(format!("{path}: expected {expected}, actual {actual}"))
            }
        }
        (Value::Object(expected), Value::Object(actual)) => {
            expected.iter().find_map(|(key, value)| {
                let child_path = format!("{path}.{key}");
                match actual.get(key) {
                    Some(actual_value) => group_difference(value, actual_value, &child_path),
                    None => Some(format!("{child_path}: expected {value}, actual <missing>")),
                }
            })
        }
        (Value::Array(expected), Value::Array(actual)) => {
            if expected.len() != actual.len() {
                return Some(format!(
                    "{path}: expected array length {}, actual {}",
                    expected.len(),
                    actual.len()
                ));
            }
            expected
                .iter()
                .zip(actual)
                .enumerate()
                .find_map(|(index, (expected, actual))| {
                    group_difference(expected, actual, &format!("{path}[{index}]"))
                })
        }
        _ if expected == actual => None,
        _ => Some(format!("{path}: expected {expected}, actual {actual}")),
    }
}

impl TelemetrySource for FoxessSource {
    async fn read(&mut self) -> Result<Telemetry, SourceErr> {
        self.read_telemetry().await
    }
}

impl FoxessSource {
    /// Read the live inverter telemetry without requiring mutable ownership.
    /// Scheduler safety tasks share this with the ordinary telemetry poll so
    /// the breaker measures FoxESS' meter, rather than planner estimates.
    pub async fn read_telemetry(&self) -> Result<Telemetry, SourceErr> {
        let readings: Vec<RealReading> = self
            .post(
                REAL_QUERY_PATH,
                json!({
                    "sns": [self.device_sn]
                }),
            )
            .await
            .map_err(|e| SourceErr::Conn(e.to_string()))?;
        let Some(reading) = readings.into_iter().find(|r| r.device_sn == self.device_sn) else {
            return Err(SourceErr::Decode(
                "FoxESS response did not include configured device".into(),
            ));
        };
        let mut fields = std::collections::BTreeMap::new();
        let mut status = std::collections::BTreeMap::new();
        for datum in reading.datas {
            if let Some(text) = status_text(&datum.variable, &datum.value) {
                status.insert(datum.variable.clone(), text);
            }
            if let Some(value) = datum.value.as_f64() {
                fields.insert(datum.variable, value);
            }
        }
        let mut telemetry = Telemetry {
            status,
            ..Telemetry::default()
        };
        match self.pv_source {
            FoxessPvSource::Strings => {
                if let Some(v) = fields.get("pvPower") {
                    telemetry.pv_power_w = Some(v * 1000.0);
                }
            }
            FoxessPvSource::Meter2 => {
                telemetry.pv_power_w = fields
                    .get("meterPower2")
                    .filter(|v| v.is_finite())
                    .map(|v| (-v).max(0.0) * 1000.0);
            }
        }
        if let Some(v) = fields.get("SoC") {
            telemetry.battery_soc_pct = Some(*v);
        }
        if let Some(v) = fields.get("generationPower") {
            telemetry.inverter_power_w = Some(v * 1000.0);
        }
        for (name, value) in fields {
            if !matches!(name.as_str(), "pvPower" | "SoC" | "generationPower")
                || (name == "pvPower" && self.pv_source == FoxessPvSource::Meter2)
            {
                telemetry.extra.insert(name, value);
            }
        }
        Ok(telemetry)
    }
}

/// Text form of an inverter status variable. FoxESS' exact JSON type for
/// these is unverified, so strings and numbers are both accepted; a JSON null
/// is kept as an empty string, which `Telemetry::active_fault` reads as "no
/// fault" while still counting as a reported field.
fn status_text(variable: &str, value: &Value) -> Option<String> {
    if !matches!(
        variable,
        crate::domain::STATUS_RUNNING_STATE
            | crate::domain::STATUS_CURRENT_FAULT
            | crate::domain::STATUS_CURRENT_FAULT_COUNT
    ) {
        return None;
    }
    match value {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Null => Some(String::new()),
        Value::Array(items) => Some(
            items
                .iter()
                .map(|item| match item {
                    Value::String(s) => s.trim().to_string(),
                    other => other.to_string(),
                })
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", "),
        ),
        other => Some(other.to_string()),
    }
}

pub(super) fn prepare_source(
    table: toml::Table,
    _: &std::collections::BTreeMap<String, crate::ports::ModelMap>,
) -> anyhow::Result<super::registry::StartSource> {
    let crate::domain::DataSource::FoxessCloud { device_sn, api_key, pv_source, .. } = table.try_into()? else {
        anyhow::bail!("foxess_cloud requires device_sn and api_key and a valid polling interval and PV source");
    };
    Ok(Box::new(move |_| Ok(Box::new(FoxessSource::new(&device_sn, &api_key)?.with_pv_source(pv_source)))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    const SCHEDULER_FIXTURE: &str = r#"{
      "enable": 1,
      "maxGroupCount": 3,
      "groups": [
        {
          "startHour": 0, "startMinute": 0, "endHour": 23, "endMinute": 59,
          "workMode": "SelfUse",
          "extraParam": {
            "fdSoc": 40.0, "fdPwr": 3000.0, "minSocOnGrid": 10.0,
            "maxSoc": 95.0, "pvLimit": 22500.0, "reactivePower": 0.0,
            "importLimit": 30000.0, "exportLimit": 30000.0,
            "firmwareOnly": 17
          }
        },
        {
          "startHour": 17, "startMinute": 0, "endHour": 19, "endMinute": 15,
          "workMode": "ForceCharge", "ownerField": "keep-me",
          "extraParam": {
            "fdSoc": 40.0, "fdPwr": 3000.0, "minSocOnGrid": 10.0,
            "maxSoc": 95.0, "pvLimit": 22500.0, "reactivePower": 0.0,
            "importLimit": 30000.0, "exportLimit": 30000.0,
            "unknownNested": {"mode": "firmware-specific"}
          }
        }
      ]
    }"#;

    fn snapshot(fixture: &str) -> SchedulerSnapshot {
        let result: SchedulerResult = serde_json::from_str(fixture).unwrap();
        SchedulerSnapshot::from_result(result).unwrap()
    }

    struct RecordingTransport {
        responses: Mutex<VecDeque<(u16, String)>>,
        calls: Mutex<Vec<(String, Value)>>,
    }

    impl RecordingTransport {
        fn new(responses: Vec<(u16, String)>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait::async_trait]
    impl FoxessTransport for RecordingTransport {
        async fn post_raw(&self, path: &str, body: Value) -> anyhow::Result<(u16, String)> {
            self.calls.lock().unwrap().push((path.to_owned(), body));
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("unexpected FoxESS request"))
        }
    }

    #[tokio::test]
    async fn shadow_transport_refuses_every_non_read_endpoint_before_request() {
        let recording = Arc::new(RecordingTransport::new(Vec::new()));
        let shadow = ShadowFoxessTransport::new(recording.clone());
        for path in [SCHEDULER_ENABLE_PATH, SCHEDULER_FLAG_SET_PATH, "/op/v9/future/write"] {
            let error = shadow.post_raw(path, json!({})).await.unwrap_err();
            assert!(error.downcast_ref::<ShadowWriteRefused>().is_some(), "{path}: {error}");
        }
        assert!(recording.calls.lock().unwrap().is_empty(), "a shadow write escaped the transport");
    }

    fn successful_envelope(result: Value) -> String {
        json!({"errno": 0, "msg": "success", "result": result}).to_string()
    }

    #[tokio::test]
    async fn shadow_source_allows_telemetry_settings_and_scheduler_reads() {
        let recording = Arc::new(RecordingTransport::new(vec![
            (200, successful_envelope(json!([{
                "deviceSN": "EXAMPLE-INVERTER",
                "datas": [{"variable": "SoC", "value": 72}]
            }]))),
            (200, successful_envelope(json!({"value": "SelfUse"}))),
            (200, successful_envelope(json!({"enable": 1, "maxGroupCount": 3, "groups": []}))),
            (200, successful_envelope(json!({"enable": true, "support": true}))),
        ]));
        let shadow = Arc::new(ShadowFoxessTransport::new(recording.clone()));
        let mut source = FoxessSource::with_transport("EXAMPLE-INVERTER", shadow);
        assert_eq!(source.read().await.unwrap().battery_soc_pct, Some(72.0));
        let settings = source.settings_with().await.unwrap();
        assert_eq!(settings.work_mode, "SelfUse");
        assert!(settings.scheduler_enabled);

        let error = source.write_scheduler_payload(&json!({}), false).await.unwrap_err();
        assert!(error.downcast_ref::<ShadowWriteRefused>().is_some());
        let calls = recording.calls.lock().unwrap();
        let paths: Vec<_> = calls.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths, [
            "/op/v1/device/real/query",
            "/op/v0/device/setting/get",
            "/op/v3/device/scheduler/get",
            "/op/v0/device/scheduler/get/flag",
        ]);
    }

    #[derive(Default)]
    struct RecordingClock {
        sleeps: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Clock for RecordingClock {
        fn now_ms(&self) -> i64 {
            0
        }

        async fn sleep(&self, duration: Duration) {
            assert_eq!(duration, SCHEDULER_VERIFICATION_RETRY_DELAY);
            self.sleeps.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn intended(
        start_hour: u8,
        start_minute: u8,
        end_hour: u8,
        end_minute: u8,
    ) -> IntendedScheduleGroup {
        IntendedScheduleGroup {
            start_hour,
            start_minute,
            end_hour,
            end_minute,
            work_mode: WorkMode::ForceCharge,
            fd_pwr: Some(4_000.0),
            fd_soc: Some(90.0),
            min_soc_on_grid: None,
            max_soc: None,
        }
    }

    fn editable_group(
        start_hour: u8,
        start_minute: u8,
        end_hour: u8,
        end_minute: u8,
    ) -> FoxessScheduleGroup {
        FoxessScheduleGroup {
            start_hour,
            start_minute,
            end_hour,
            end_minute,
            work_mode: "ForceCharge".into(),
            force_power_w: Some(4_000.0),
            target_soc_pct: Some(90.0),
            min_soc_on_grid_pct: Some(10.0),
            max_soc_pct: Some(95.0),
            temporary: false,
        }
    }

    #[test]
    fn dashboard_group_validation_names_each_rejected_field_and_bound() {
        let mut group = editable_group(20, 0, 21, 0);
        group.force_power_w = Some(30_001.0);
        assert_eq!(
            validate_schedule_group(&group).unwrap_err(),
            "fd_pwr must be between 0 and 30000"
        );
        group.force_power_w = Some(4_000.0);
        group.target_soc_pct = Some(96.0);
        group.max_soc_pct = Some(95.0);
        assert_eq!(
            validate_schedule_group(&group).unwrap_err(),
            "max_soc (95) must be at least fd_soc (96)"
        );
        group.work_mode = "GridFirst".into();
        assert!(
            validate_schedule_group(&group)
                .unwrap_err()
                .contains("work_mode must be one of")
        );
    }

    #[test]
    fn dashboard_group_validation_covers_times_soc_bounds_and_crossing() {
        let mut group = editable_group(20, 0, 21, 0);
        group.start_hour = 24;
        assert_eq!(
            validate_schedule_group(&group).unwrap_err(),
            "start_hour must be between 0 and 23"
        );
        group.start_hour = 20;
        group.end_minute = 61;
        assert_eq!(
            validate_schedule_group(&group).unwrap_err(),
            "end_minute must be between 0 and 59"
        );
        group.end_minute = 0;
        group.end_hour = 20;
        assert!(
            validate_schedule_group(&group)
                .unwrap_err()
                .contains("start must be before end")
        );
        group.end_hour = 21;
        group.min_soc_on_grid_pct = Some(96.0);
        group.max_soc_pct = Some(95.0);
        assert_eq!(
            validate_schedule_group(&group).unwrap_err(),
            "max_soc (95) must be at least min_soc_on_grid (96)"
        );
    }

    #[test]
    fn semantic_verification_accepts_numeric_normalisation_and_added_defaults() {
        let expected = vec![json!({
            "startHour": 17,
            "startMinute": 0,
            "endHour": 19,
            "endMinute": 15,
            "workMode": "ForceCharge",
            "extraParam": { "fdPwr": 4854, "fdSoc": 50, "maxSoc": 91 }
        })];
        let actual = vec![json!({
            "startHour": 17.0,
            "startMinute": 0.0,
            "endHour": 19.0,
            "endMinute": 15.0,
            "workMode": "ForceCharge",
            "extraParam": {
                "fdPwr": 4854.0,
                "fdSoc": 50.0,
                "maxSoc": 91.0,
                "importLimit": 100000.0,
                "exportLimit": 100000.0
            }
        })];

        assert!(verify_group_set(&expected, &actual).is_ok());
    }

    #[test]
    fn semantic_verification_rejects_missing_or_changed_groups_with_a_difference() {
        let expected = vec![json!({
            "startHour": 17,
            "startMinute": 0,
            "endHour": 19,
            "endMinute": 15,
            "workMode": "ForceCharge",
            "extraParam": { "maxSoc": 91 }
        })];

        assert!(
            verify_group_set(&expected, &[])
                .unwrap_err()
                .contains("expected 1 groups")
        );
        let altered = vec![json!({
            "startHour": 17.0,
            "startMinute": 0.0,
            "endHour": 19.0,
            "endMinute": 15.0,
            "workMode": "ForceCharge",
            "extraParam": { "maxSoc": 90.0 }
        })];
        assert!(
            verify_group_set(&expected, &altered)
                .unwrap_err()
                .contains("group.extraParam.maxSoc: expected 91, actual 90.0")
        );
    }

    #[tokio::test]
    async fn scheduler_verification_retries_a_stale_read_until_it_matches() {
        let expected = vec![json!({
            "startHour": 17,
            "startMinute": 0,
            "endHour": 19,
            "endMinute": 15,
            "workMode": "ForceCharge",
            "extraParam": { "maxSoc": 91 }
        })];
        let stale = vec![json!({
            "startHour": 17,
            "startMinute": 0,
            "endHour": 19,
            "endMinute": 15,
            "workMode": "ForceCharge",
            "extraParam": { "maxSoc": 90 }
        })];
        let mut read_backs = VecDeque::from([
            snapshot(&json!({ "enable": 1, "maxGroupCount": 3, "groups": stale }).to_string()),
            snapshot(
                &json!({ "enable": 1, "maxGroupCount": 3, "groups": expected.clone() }).to_string(),
            ),
        ]);
        let delays = Arc::new(AtomicUsize::new(0));
        let delay_counter = Arc::clone(&delays);

        let verified = verify_scheduler_write_with_retry(
            &expected,
            || std::future::ready(Ok(read_backs.pop_front().expect("read-back fixture"))),
            move |duration| {
                assert_eq!(duration, SCHEDULER_VERIFICATION_RETRY_DELAY);
                delay_counter.fetch_add(1, Ordering::SeqCst);
                std::future::ready(())
            },
        )
        .await
        .expect("the second read-back matches");

        assert_eq!(raw_groups(&verified), expected);
        assert_eq!(delays.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn scheduler_verification_reports_the_final_difference_after_all_stale_reads() {
        let expected = vec![json!({
            "startHour": 17,
            "startMinute": 0,
            "endHour": 19,
            "endMinute": 15,
            "workMode": "ForceCharge",
            "extraParam": { "maxSoc": 91 }
        })];
        let stale = vec![json!({
            "startHour": 17,
            "startMinute": 0,
            "endHour": 19,
            "endMinute": 15,
            "workMode": "ForceCharge",
            "extraParam": { "maxSoc": 90 }
        })];
        let stale_snapshot =
            snapshot(&json!({ "enable": 1, "maxGroupCount": 3, "groups": stale }).to_string());
        let reads = Arc::new(AtomicUsize::new(0));
        let read_counter = Arc::clone(&reads);
        let delays = Arc::new(AtomicUsize::new(0));
        let delay_counter = Arc::clone(&delays);

        let error = verify_scheduler_write_with_retry(
            &expected,
            move || {
                read_counter.fetch_add(1, Ordering::SeqCst);
                std::future::ready(Ok(stale_snapshot.clone()))
            },
            move |_| {
                delay_counter.fetch_add(1, Ordering::SeqCst);
                std::future::ready(())
            },
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains(&format!(
            "could not be confirmed after {SCHEDULER_VERIFICATION_ATTEMPTS} read-back attempts"
        )));
        assert!(
            error.contains("group.extraParam.maxSoc: expected 91, actual 90"),
            "{error}"
        );
        assert_eq!(
            reads.load(Ordering::SeqCst),
            SCHEDULER_VERIFICATION_ATTEMPTS
        );
        assert_eq!(
            delays.load(Ordering::SeqCst),
            SCHEDULER_VERIFICATION_ATTEMPTS - 1
        );
    }

    #[test]
    fn upsert_replaces_exact_group_preserving_unknown_fields() {
        let current = snapshot(SCHEDULER_FIXTURE);
        let original = current.groups[0].public_group();
        let replacement = editable_group(20, 0, 21, 0);

        let plan = plan_upsert("FOX-123", &current, Some(&original), &replacement).unwrap();
        let written = &plan.payload["groups"][0];
        assert_eq!(written["startHour"], 20);
        assert_eq!(written["workMode"], "ForceCharge");
        assert_eq!(written["ownerField"], "keep-me");
        assert_eq!(
            written["extraParam"]["unknownNested"]["mode"],
            "firmware-specific"
        );
        assert!(
            plan.payload["groups"]
                .as_array()
                .unwrap()
                .iter()
                .all(|group| group["startHour"] != 0 || group["endHour"] != 23)
        );
    }

    #[test]
    fn upsert_refuses_overlap_and_ambiguous_original_without_writing() {
        let current = snapshot(SCHEDULER_FIXTURE);
        let error =
            plan_upsert("FOX-123", &current, None, &editable_group(18, 0, 20, 0)).unwrap_err();
        assert!(error.contains("overlaps existing ForceCharge"), "{error}");

        let first = current.groups[0].raw.clone();
        let mut second = first.clone();
        second["ownerField"] = json!("different");
        let duplicate = snapshot(
            &json!({
                "enable": 1,
                "maxGroupCount": 3,
                "groups": [first, second],
            })
            .to_string(),
        );
        let error = plan_upsert(
            "FOX-123",
            &duplicate,
            Some(&duplicate.groups[0].public_group()),
            &editable_group(20, 0, 21, 0),
        )
        .unwrap_err();
        assert!(error.contains("ambiguous edit"), "{error}");
    }

    #[test]
    fn payload_preserves_unknown_fields_and_drops_the_filler_group() {
        let snapshot = snapshot(SCHEDULER_FIXTURE);
        assert_eq!(snapshot.groups.len(), 1, "the 00:00-23:59 filler is hidden");
        assert!(
            snapshot.default_filler_group_present,
            "the dashboard must warn before a write removes the hidden filler"
        );
        let untouched = snapshot.groups[0].raw.clone();

        let SchedulerAppendPlan::Write(plan) =
            plan_append("FOX-123", &snapshot, &intended(20, 0, 21, 0)).unwrap()
        else {
            panic!("expected append write")
        };
        let groups = plan.payload["groups"].as_array().unwrap();
        assert_eq!(plan.payload["deviceSN"], "FOX-123");
        assert_eq!(groups.len(), 2, "filler must never be sent back");
        assert_eq!(
            groups[0], untouched,
            "untouched group JSON must survive exactly"
        );
        assert_eq!(groups[0]["ownerField"], "keep-me");
        assert_eq!(
            groups[0]["extraParam"]["unknownNested"]["mode"],
            "firmware-specific"
        );

        let added = &groups[1];
        assert_eq!(added["workMode"], "ForceCharge");
        assert_eq!(added["extraParam"]["fdPwr"], 4_000.0);
        assert_eq!(added["extraParam"]["fdSoc"], 90.0);
        assert_eq!(added["extraParam"]["pvLimit"], 22_500.0);
        assert_eq!(added["extraParam"]["firmwareOnly"], 17);
    }

    #[test]
    fn exceeding_max_group_count_is_refused() {
        let fixture = SCHEDULER_FIXTURE.replace("\"maxGroupCount\": 3", "\"maxGroupCount\": 1");
        let error =
            plan_append("FOX-123", &snapshot(&fixture), &intended(20, 0, 21, 0)).unwrap_err();
        assert!(error.contains("maxGroupCount 1"), "{error}");
    }

    #[test]
    fn overlapping_an_existing_window_is_refused_with_the_conflict() {
        let conflict = plan_append(
            "FOX-123",
            &snapshot(SCHEDULER_FIXTURE),
            &intended(18, 30, 19, 30),
        )
        .unwrap();
        assert!(
            matches!(conflict, SchedulerAppendPlan::Conflict(ref message) if message.contains("overlaps existing ForceCharge period 17:00-19:15"))
        );
    }

    #[test]
    fn overlap_with_identical_group_is_adopted_not_retried() {
        // Identical groups should be adopted to avoid retrying overlap conflicts.
        let original = snapshot(SCHEDULER_FIXTURE);
        let SchedulerAppendPlan::Write(first) =
            plan_append("FOX-123", &original, &intended(20, 0, 21, 0)).unwrap()
        else {
            panic!("expected append")
        };
        let current = snapshot(
            &json!({"enable": 1, "maxGroupCount": 3, "groups": first.expected_groups}).to_string(),
        );
        let adopted = plan_append("FOX-123", &current, &intended(20, 0, 21, 0)).unwrap();
        assert!(
            matches!(adopted, SchedulerAppendPlan::AlreadyPresent(_)),
            "{adopted:?}"
        );
    }

    #[test]
    fn owner_edited_group_is_never_removed() {
        let original = snapshot(SCHEDULER_FIXTURE);
        let SchedulerAppendPlan::Write(plan) =
            plan_append("FOX-123", &original, &intended(20, 0, 21, 0)).unwrap()
        else {
            panic!("expected append write")
        };
        let expected = plan.added_group.unwrap();
        let receipt = SchedulerReceipt {
            target: None,
            group: expected.clone(),
            verified_index: 1,
        };
        let mut current_groups = plan.expected_groups;
        current_groups[1]["extraParam"]["fdSoc"] = json!(91.0);
        let current = snapshot(
            &json!({
                "enable": 1,
                "maxGroupCount": 3,
                "groups": current_groups,
            })
            .to_string(),
        );

        assert!(matches!(
            plan_cleanup("FOX-123", &current, &receipt),
            SchedulerCleanupPlan::SkipOwnerEdited
        ));
        assert_ne!(current.groups[1].raw, expected);
    }

    #[test]
    fn cleanup_removes_only_the_identical_verified_group() {
        let original = snapshot(SCHEDULER_FIXTURE);
        let SchedulerAppendPlan::Write(plan) =
            plan_append("FOX-123", &original, &intended(20, 0, 21, 0)).unwrap()
        else {
            panic!("expected append write")
        };
        let receipt = SchedulerReceipt {
            target: None,
            group: plan.added_group.clone().unwrap(),
            verified_index: 1,
        };
        let current = snapshot(
            &json!({
                "enable": 1,
                "maxGroupCount": 3,
                "groups": plan.expected_groups,
            })
            .to_string(),
        );

        let SchedulerCleanupPlan::Write(cleanup) = plan_cleanup("FOX-123", &current, &receipt)
        else {
            panic!("identical verified group should be removable");
        };
        let groups = cleanup.payload["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0], original.groups[0].raw);
    }

    #[test]
    fn cleanup_keeps_a_legacy_hh00_end_group_under_automation_ownership() {
        // Older receipts used an inclusive end minute of 12:00 for an 11:00–12:00 event. The
        // persisted receipt remains the authority for cleanup: do not mistake
        // that old inclusive endpoint for an owner edit or a foreign group.
        let original = snapshot(SCHEDULER_FIXTURE);
        let legacy = build_group(&intended(11, 0, 12, 0), &original.extra_template);
        let receipt = SchedulerReceipt {
            target: None,
            group: legacy.clone(),
            verified_index: 1,
        };
        let current = snapshot(
            &json!({
                "enable": 1,
                "maxGroupCount": 3,
                "groups": [original.groups[0].raw.clone(), legacy],
            })
            .to_string(),
        );

        assert!(receipt.matches_group(&current.groups[1].raw));
        assert!(matches!(
            plan_cleanup("FOX-123", &current, &receipt),
            SchedulerCleanupPlan::Write(_)
        ));
    }

    #[test]
    fn cleanup_finds_semantic_receipt_after_axle_reorders_groups() {
        // External reordering changes only the verified index.
        let original = snapshot(SCHEDULER_FIXTURE);
        let SchedulerAppendPlan::Write(plan) =
            plan_append("FOX-123", &original, &intended(20, 0, 21, 0)).unwrap()
        else {
            panic!("expected append")
        };
        let receipt = SchedulerReceipt {
            target: None,
            group: plan.added_group.clone().unwrap(),
            verified_index: 1,
        };
        let mut reordered = plan.expected_groups;
        reordered.reverse();
        let current =
            snapshot(&json!({"enable": 1, "maxGroupCount": 3, "groups": reordered}).to_string());
        assert!(matches!(
            plan_cleanup("FOX-123", &current, &receipt),
            SchedulerCleanupPlan::Write(_)
        ));
    }

    #[test]
    fn cleanup_marks_missing_receipt_already_absent() {
        // Removal of a group ends the automation’s ownership of it.
        let original = snapshot(SCHEDULER_FIXTURE);
        let receipt = SchedulerReceipt {
            target: None,
            group: build_group(&intended(20, 0, 21, 0), &original.extra_template),
            verified_index: 1,
        };
        assert!(matches!(
            plan_cleanup("FOX-123", &original, &receipt),
            SchedulerCleanupPlan::AlreadyAbsent
        ));
    }

    #[test]
    fn delete_preserves_unknown_fields_and_does_not_resend_the_filler() {
        let original = snapshot(SCHEDULER_FIXTURE);
        let untouched = original.groups[0].raw.clone();
        let SchedulerAppendPlan::Write(appended) =
            plan_append("FOX-123", &original, &intended(20, 0, 21, 0)).unwrap()
        else {
            panic!("expected append write")
        };
        let current = snapshot(
            &json!({
                "enable": 1,
                "maxGroupCount": 3,
                "groups": appended.expected_groups,
            })
            .to_string(),
        );
        let requested = current.groups[1].public_group();

        let deletion = plan_delete("FOX-123", &current, &requested).unwrap();
        let groups = deletion.payload["groups"].as_array().unwrap();

        assert_eq!(groups, &[untouched]);
        assert_eq!(groups[0]["ownerField"], "keep-me");
        assert_eq!(
            groups[0]["extraParam"]["unknownNested"]["mode"],
            "firmware-specific"
        );
        assert!(groups.iter().all(|group| {
            !(group["startHour"] == 0
                && group["startMinute"] == 0
                && group["endHour"] == 23
                && group["endMinute"] == 59)
        }));
    }

    #[test]
    fn delete_refuses_a_group_that_is_not_found() {
        let current = snapshot(SCHEDULER_FIXTURE);
        let mut requested = current.groups[0].public_group();
        requested.start_minute = 1;

        let error = plan_delete("FOX-123", &current, &requested).unwrap_err();

        assert!(error.contains("was not found"), "{error}");
    }

    #[test]
    fn delete_refuses_an_ambiguous_content_match() {
        let original = snapshot(SCHEDULER_FIXTURE);
        let first = original.groups[0].raw.clone();
        let mut second = first.clone();
        second["ownerField"] = json!("different-unknown-value");
        let current = snapshot(
            &json!({
                "enable": 1,
                "maxGroupCount": 3,
                "groups": [first, second],
            })
            .to_string(),
        );
        let requested = current.groups[0].public_group();

        let error = plan_delete("FOX-123", &current, &requested).unwrap_err();

        assert!(error.contains("matched more than once"), "{error}");
    }

    #[test]
    fn deleting_the_only_group_builds_an_explicit_empty_groups_payload() {
        let current = snapshot(SCHEDULER_FIXTURE);
        let requested = current.groups[0].public_group();

        let deletion = plan_delete("FOX-123", &current, &requested).unwrap();

        assert_eq!(deletion.payload["deviceSN"], "FOX-123");
        assert_eq!(deletion.payload["groups"], json!([]));
    }

    #[test]
    fn foxess_write_failure_text_is_preserved() {
        let error =
            decode_envelope::<Value>(r#"{"errno": 44096, "msg": "Write Failure", "result": null}"#)
                .unwrap_err()
                .to_string();

        assert!(error.contains("Write Failure"), "{error}");
    }

    /// The v0 scheduler flag response uses a boolean `enable`. The v3 group
    /// response uses a numeric flag, so the endpoints require separate models.
    #[test]
    fn scheduler_flag_response_decodes_the_live_boolean_shape() {
        let body = r#"{"enable": true, "support": true}"#;
        let flag: SchedulerFlagResult = serde_json::from_str(body).expect("live flag shape");
        assert!(flag.enable);
        assert!(flag.support);

        let disabled: SchedulerFlagResult =
            serde_json::from_str(r#"{"enable": false, "support": true}"#).expect("disabled shape");
        assert!(!disabled.enable);

        // The v3 group read uses a number for the same concept; if the two ever
        // converge, this assertion is the thing that should start failing.
        assert!(
            serde_json::from_str::<SchedulerFlagResult>(r#"{"enable": 1, "support": true}"#)
                .is_err(),
            "the flag endpoint is boolean-typed; a numeric shape means the API changed"
        );
    }

    #[tokio::test]
    async fn injected_transport_receives_the_production_upsert_payload() {
        let replacement = editable_group(20, 0, 21, 0);
        let expected = plan_upsert("FOX-123", &snapshot(SCHEDULER_FIXTURE), None, &replacement)
            .expect("fixture accepts the replacement");
        let before: Value = serde_json::from_str(SCHEDULER_FIXTURE).unwrap();
        let after = json!({
            "enable": 1,
            "maxGroupCount": 3,
            "groups": expected.expected_groups.clone(),
        });
        let transport = Arc::new(RecordingTransport::new(vec![
            (200, successful_envelope(before)),
            (200, successful_envelope(json!({}))),
            (200, successful_envelope(after)),
        ]));
        let source = FoxessSource::with_transport("FOX-123", transport.clone());

        let result = source
            .upsert_schedule_group_with(None, &replacement, false)
            .await
            .expect("the real source accepts the fake's envelopes");

        assert_eq!(result, SchedulerMutationResult::Applied);
        let calls = transport.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0],
            (SCHEDULER_GET_PATH.into(), json!({"deviceSN": "FOX-123"}))
        );
        assert_eq!(calls[1].0, SCHEDULER_ENABLE_PATH);
        assert_eq!(
            calls[1].1,
            scheduler_payload("FOX-123", &expected.expected_groups),
            "the transport receives the payload produced by the existing scheduler planner"
        );
        assert_eq!(
            calls[2],
            (SCHEDULER_GET_PATH.into(), json!({"deviceSN": "FOX-123"}))
        );
    }

    #[tokio::test]
    async fn injected_clock_advances_scheduler_read_back_without_wall_clock_sleep() {
        let replacement = editable_group(20, 0, 21, 0);
        let expected = plan_upsert("FOX-123", &snapshot(SCHEDULER_FIXTURE), None, &replacement)
            .expect("fixture accepts the replacement");
        let before: Value = serde_json::from_str(SCHEDULER_FIXTURE).unwrap();
        let after = json!({
            "enable": 1,
            "maxGroupCount": 3,
            "groups": expected.expected_groups,
        });
        let transport = Arc::new(RecordingTransport::new(vec![
            (200, successful_envelope(before.clone())),
            (200, successful_envelope(json!({}))),
            (200, successful_envelope(before)),
            (200, successful_envelope(after)),
        ]));
        let clock = Arc::new(RecordingClock::default());
        let source = FoxessSource::with_transport_and_clock("FOX-123", transport, clock.clone());

        source
            .upsert_schedule_group_with(None, &replacement, false)
            .await
            .expect("the second read-back confirms the write");

        assert_eq!(clock.sleeps.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dry_run_returns_before_any_scheduler_request() {
        let source =
            FoxessSource::with_transport("FOX-123", Arc::new(RecordingTransport::new(Vec::new())));
        let payload = json!({"deviceSN": "FOX-123", "groups": []});

        let result = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            source.write_scheduler_payload(&payload, true),
        )
        .await
        .expect("dry-run must not wait for network")
        .unwrap();
        assert_eq!(result, SchedulerWriteDispatch::DryRun);
    }

    #[tokio::test]
    async fn toggle_dry_run_makes_no_scheduler_request() {
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            FoxessSource::set_scheduler_enabled("FOX-123", "unused-in-dry-run", true, true),
        )
        .await
        .expect("dry-run must not wait for network")
        .unwrap();

        assert_eq!(result, SchedulerMutationResult::DryRun);
    }

    #[tokio::test]
    async fn delete_dry_run_makes_no_scheduler_request() {
        let requested = snapshot(SCHEDULER_FIXTURE).groups[0].public_group();
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            FoxessSource::delete_schedule_group("FOX-123", "unused-in-dry-run", &requested, true),
        )
        .await
        .expect("dry-run must not wait for network")
        .unwrap();

        assert_eq!(result, SchedulerMutationResult::DryRun);
    }

    #[tokio::test]
    async fn other_group_dry_runs_make_no_scheduler_request() {
        let replacement = editable_group(20, 0, 21, 0);
        let upsert = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            FoxessSource::upsert_schedule_group(
                "FOX-123",
                "unused-in-dry-run",
                None,
                &replacement,
                true,
            ),
        )
        .await
        .expect("upsert dry-run must not wait for network")
        .unwrap();
        assert_eq!(upsert, SchedulerMutationResult::DryRun);

        let append = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            FoxessSource::append_schedule_group_durable(
                "FOX-123",
                "unused-in-dry-run",
                &intended(20, 0, 21, 0),
                true,
                |_| Ok(()),
            ),
        )
        .await
        .expect("append dry-run must not wait for network")
        .unwrap();
        assert!(matches!(append, SchedulerApplyResult::DryRun));

        let cleanup = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            FoxessSource::cleanup_schedule_group(
                "FOX-123",
                "unused-in-dry-run",
                &SchedulerReceipt {
                    target: None,
                    group: json!({}),
                    verified_index: 0,
                },
                true,
            ),
        )
        .await
        .expect("cleanup dry-run must not wait for network")
        .unwrap();
        assert_eq!(cleanup, SchedulerCleanupResult::DryRun);
    }

    // The status shapes below are ASSUMED, not captured from FoxESS: a live
    // sample could not be fetched when this was written. Both string and
    // numeric forms are tested so either real shape is handled.
    fn real_query_response(datas: Value) -> String {
        successful_envelope(json!([{ "deviceSN": "SN1", "datas": datas }]))
    }

    #[tokio::test]
    async fn telemetry_meter2_solar_mapping() {
        // An AC-coupled system can report negative meterPower2 while pvPower is zero.
        for (mode, meter, expected) in [
            (FoxessPvSource::Meter2, Some(-1.282), Some(1282.0)),
            (FoxessPvSource::Strings, Some(-1.282), Some(0.0)),
            (FoxessPvSource::Meter2, Some(0.002), Some(0.0)),
            (FoxessPvSource::Meter2, None, None),
        ] {
            let mut datas = vec![json!({"variable": "pvPower", "value": 0.0})];
            if let Some(value) = meter {
                datas.push(json!({"variable": "meterPower2", "value": value}));
            }
            let transport = Arc::new(RecordingTransport::new(vec![(
                200,
                real_query_response(json!(datas)),
            )]));
            let telemetry = FoxessSource::with_transport("SN1", transport)
                .with_pv_source(mode)
                .read_telemetry()
                .await
                .unwrap();
            assert_eq!(telemetry.pv_power_w, expected);
            assert_eq!(telemetry.extra.get("meterPower2").copied(), meter);
            if mode == FoxessPvSource::Meter2 {
                assert_eq!(telemetry.extra.get("pvPower"), Some(&0.0));
            } else {
                assert!(!telemetry.extra.contains_key("pvPower"));
            }
        }
    }

    #[tokio::test]
    async fn telemetry_keeps_text_fault_and_running_state() {
        let transport = Arc::new(RecordingTransport::new(vec![(
            200,
            real_query_response(json!([
                {"variable": "pvPower", "unit": "kW", "value": 0.0},
                {"variable": "SoC", "unit": "%", "value": 77},
                {"variable": "runningState", "value": "165"},
                {"variable": "currentFault", "value": "242 Meter Lost"},
                {"variable": "currentFaultCount", "value": "1"},
                {"variable": "someOtherText", "value": "ignored"}
            ])),
        )]));
        let source = FoxessSource::with_transport("SN1", transport);
        let telemetry = source.read_telemetry().await.unwrap();
        assert_eq!(telemetry.battery_soc_pct, Some(77.0));
        assert_eq!(telemetry.status.get("runningState").map(String::as_str), Some("165"));
        assert_eq!(telemetry.active_fault().as_deref(), Some("242 Meter Lost"));
        assert!(!telemetry.status.contains_key("someOtherText"));
        assert!(!telemetry.extra.contains_key("someOtherText"));
    }

    #[tokio::test]
    async fn telemetry_accepts_numeric_and_empty_status_values() {
        let transport = Arc::new(RecordingTransport::new(vec![(
            200,
            real_query_response(json!([
                {"variable": "runningState", "value": 163},
                {"variable": "currentFault", "value": ""},
                {"variable": "currentFaultCount", "value": 0}
            ])),
        )]));
        let source = FoxessSource::with_transport("SN1", transport);
        let telemetry = source.read_telemetry().await.unwrap();
        assert_eq!(telemetry.status.get("runningState").map(String::as_str), Some("163"));
        // Numeric status still reaches `extra`, exactly as before this change.
        assert_eq!(telemetry.extra.get("currentFaultCount"), Some(&0.0));
        assert!(telemetry.fault_reported());
        assert_eq!(telemetry.active_fault(), None);
    }
}
