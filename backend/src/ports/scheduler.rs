use crate::domain::Telemetry;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SchedulerSettings {
    pub work_mode: String,
    pub scheduler_enabled: bool,
    pub max_group_count: u32,
    /// FoxESS' implicit all-day entry is not representable by the public API.
    /// Any scheduler write omits it, which causes the device to remove it.
    pub default_filler_group_present: bool,
    pub groups: Vec<ScheduleGroup>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleGroup {
    pub start_hour: u8,
    pub start_minute: u8,
    pub end_hour: u8,
    pub end_minute: u8,
    pub work_mode: String,
    pub force_power_w: Option<f64>,
    pub target_soc_pct: Option<f64>,
    pub min_soc_on_grid_pct: Option<f64>,
    pub max_soc_pct: Option<f64>,
    /// REST sets this for a current, receipt-owned Octopus group. It is never
    /// accepted from a dashboard mutation, so identity remains FoxESS content.
    #[serde(default, skip_deserializing)]
    pub temporary: bool,
}

/// Proof of which exact scheduler entry a successful write added. Cleanup is
/// deliberately tied to the verified post-write position and raw value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchedulerReceipt {
    pub(crate) group: Value,
    pub(crate) verified_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target: Option<String>,
}

impl SchedulerReceipt {
    pub fn raw_group(&self) -> Value {
        self.group.clone()
    }

    /// Create ownership evidence for a scheduler target and its observed entry.
    pub fn new(group: Value, verified_index: usize, target: String) -> Self {
        Self {
            group,
            verified_index,
            target: Some(target),
        }
    }
}

#[derive(Debug, Clone)]
pub enum SchedulerApplyResult {
    DryRun,
    Applied(SchedulerReceipt),
    /// The guarded pre-write read found the precise group we meant to add.
    /// It is already on the inverter, so adopt it and retain a receipt for
    /// the same receipt-bound cleanup path as a fresh write.
    AlreadyPresent(SchedulerReceipt),
    /// A different group occupies the requested window. This is deliberately
    /// typed so the caller can apply its durable retry policy without parsing
    /// a FoxESS (or our own) error string.
    Conflict {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerMutationResult {
    DryRun,
    Applied,
}

#[derive(Debug, thiserror::Error)]
pub enum SchedulerDeleteError {
    #[error("{0}")]
    Rejected(String),
    #[error(transparent)]
    Upstream(#[from] anyhow::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum SchedulerUpsertError {
    #[error("{0}")]
    Rejected(String),
    #[error(transparent)]
    Upstream(#[from] anyhow::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerCleanupResult {
    DryRun,
    Removed,
    AlreadyAbsent,
    SkippedOwnerEdited,
    Ambiguous,
}

/// Local scheduler time bounds with inclusive end minutes.
#[derive(Deserialize)]
pub struct ObservedSchedulePeriod {
    #[serde(alias = "startHour")]
    pub start_hour: u8,
    #[serde(alias = "startMinute")]
    pub start_minute: u8,
    #[serde(alias = "endHour")]
    pub end_hour: u8,
    #[serde(alias = "endMinute")]
    pub end_minute: u8,
    #[serde(alias = "workMode")]
    pub work_mode: String,
}

/// Scheduler operations for a specific inverter. Adapters preserve unrelated
/// groups and verify writes. Automation persists ownership before dispatch.
#[async_trait]
pub trait SchedulerControl: Send + Sync {
    /// Read-only scheduler observation for third-party wipe detection.
    async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>>;

    /// The live meter sample used by the independent money breaker.
    async fn read_live_telemetry(&self) -> anyhow::Result<Telemetry> {
        anyhow::bail!("scheduler control does not expose live meter telemetry")
    }

    async fn append_schedule_group_durable(
        &self,
        group: &crate::domain::IntendedScheduleGroup,
        dry_run: bool,
        persist_before_write: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()>
              + Send
              + Sync),
    ) -> anyhow::Result<SchedulerApplyResult>;

    async fn cleanup_schedule_group(
        &self,
        receipt: &SchedulerReceipt,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerCleanupResult>;

    /// Stable identifier used for site diagnostics.
    fn device_sn(&self) -> &str;

    /// Scope durable receipts to a driver and physical inverter.
    fn receipt_target(&self) -> Option<String> {
        None
    }

    fn owns_receipt(&self, receipt: &SchedulerReceipt) -> bool {
        self.receipt_target() == receipt.target
    }

    fn receipt_matches(&self, receipt: &SchedulerReceipt, group: &Value) -> bool {
        self.owns_receipt(receipt) && &receipt.group == group
    }

    /// Decode time and work mode from the opaque observation used by the breaker.
    fn observed_period(&self, group: &Value) -> Option<ObservedSchedulePeriod> {
        serde_json::from_value(group.clone()).ok()
    }

    async fn settings(&self) -> anyhow::Result<SchedulerSettings> {
        anyhow::bail!("scheduler settings are unavailable")
    }

    fn receipt_matches_display(&self, receipt: &Value, group: &ScheduleGroup) -> bool {
        serde_json::to_value(group).is_ok_and(|value| &value == receipt)
    }

    async fn set_enabled(
        &self,
        _enabled: bool,
        _dry_run: bool,
    ) -> anyhow::Result<SchedulerMutationResult> {
        anyhow::bail!("scheduler flag control is unavailable")
    }

    async fn delete_group(
        &self,
        _group: &ScheduleGroup,
        _dry_run: bool,
    ) -> Result<SchedulerMutationResult, SchedulerDeleteError> {
        Err(anyhow::anyhow!("manual scheduler deletion is unavailable").into())
    }

    async fn upsert_group(
        &self,
        _original: Option<&ScheduleGroup>,
        _group: &ScheduleGroup,
        _dry_run: bool,
    ) -> Result<SchedulerMutationResult, SchedulerUpsertError> {
        Err(anyhow::anyhow!("manual scheduler editing is unavailable").into())
    }
}
