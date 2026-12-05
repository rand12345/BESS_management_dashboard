//! App core: a `Supervisor` that reconciles one polling task per inverter
//! against the live `AppConfig`. Editing config (via the REST `ConfigService`)
//! persists it and calls `reconcile()`, which hot-reloads running tasks with no
//! restart: new inverters are spawned, removed ones aborted, and ones whose
//! data source / model map / effective poll interval changed are restarted.
pub(crate) use crate::ports::SchedulerControl;
use crate::ports::{SchedulerApplyResult, SchedulerCleanupResult, SchedulerReceipt};
pub(crate) mod cost_ledger;
use crate::adapters::registry::{
    EnergyProviderContext, EnergyProviderFactory, LiveTelemetrySource, SchedulerControlFactory,
    TelemetrySourceFactory,
};
#[cfg(test)]
use crate::{adapters::octopus::OctopusClient, domain::{FlexEventKind, OctopusSiteCfg}};
use crate::adapters::ws_api::WsApi;
use crate::domain::{
    AlertCode, AlertEvaluation, AlertThresholds, DataSource, FlexCapacityStatus, FlexEvent,
    FlexParticipation, FlexPolicy, FlexSafetyClass, Inverter, MoneyBreakerStatus, NotificationDispatcher,

    OwnerNotification, ScheduleIntent, Site, Snapshot, Telemetry, credited_import_kwh,
    evaluate_with_coverage, event_to_schedule,
};
use crate::ports::{
    AlertRecord, AppConfig, ConfigService, ConfigStore, FlexAuditRecord, FlexEventReader,
    FlexEventSource, FlexMutationError, HistPoint, HistoryStore, ModelMap,
    OctopusRefusal, InstanceMode, ProviderCapabilities,
};
use async_trait::async_trait;
use chrono::{Datelike, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

/// Sentinel "site" id used in a poll-task key (`__orphan__::inverter[::battery]`)
/// for devices with no site assignment. Keeps orphan keys globally distinct from
/// sited ones and tags their snapshots so the frontend can bucket them.
const ORPHAN_SITE: &str = "__orphan__";
const FOXESS_POLL_FLOOR_MS: u64 = 60_000;
const OCTOPUS_POLL_FLOOR_MS: u64 = 15 * 60 * 1_000;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(15 * 60);
/// Keep a stuck integration visible after exponential backoff has saturated,
/// without repeating its error on every retry.
const FAILURE_WARNING_INTERVAL: Duration = Duration::from_secs(15 * 60);
const REFUSAL_BACKOFF_CAP: Duration = Duration::from_secs(8 * 60 * 60);
pub(crate) const MONEY_BREAKER_LIMIT_KWH: f64 = 0.25;
/// The current IOG rate used for the owner's breaker notification. Billing is
/// still based on Octopus's actual statement; this makes the immediate alert
/// legible in pounds without pretending the meter is a tariff feed.
const IOG_RATE_GBP_PER_KWH: f64 = 0.2984;

#[cfg(test)]
mod octopus_isolation_tests;
#[cfg(test)]
mod template_provider_tests;

/// Test/simulator-only mutation switches.  This value belongs to one tick
/// context, never process-global state, so parallel simulations stay isolated.
#[cfg(any(test, feature = "sim"))]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SimFaultConfig {
    pub(crate) skip_planner_write_gate: bool,
    pub(crate) bypass_hardware_guard: bool,
    pub(crate) disable_watchdog: bool,
    /// Simulator-only accounting mutation. It affects invariant/reporting
    /// code, never the production money breaker credit rule.
    pub(crate) simulator_credit_rule_disagrees: bool,
}

/// Per-run control context.  Release builds contain no simulation fault data.
#[derive(Default)]
pub(crate) struct OctopusTickContext {
    #[cfg(any(test, feature = "sim"))]
    sim_faults: SimFaultConfig,
}

impl OctopusTickContext {
    #[cfg(any(test, feature = "sim"))]
    pub(crate) fn with_sim_faults(sim_faults: SimFaultConfig) -> Self {
        Self { sim_faults }
    }

    fn planner_write_gate_open(&self, event_start_ms: i64, now_ms: i64, timezone: &str) -> bool {
        #[cfg(any(test, feature = "sim"))]
        if self.sim_faults.skip_planner_write_gate {
            return true;
        }
        write_window_open(event_start_ms, now_ms, timezone)
    }

    fn hardware_guard_enabled(&self) -> bool {
        #[cfg(any(test, feature = "sim"))]
        {
            !self.sim_faults.bypass_hardware_guard
        }
        #[cfg(not(any(test, feature = "sim")))]
        {
            true
        }
    }

    #[cfg(any(test, feature = "sim"))]
    pub(crate) fn watchdog_enabled(&self) -> bool {
        !self.sim_faults.disable_watchdog
    }

    #[cfg(any(test, feature = "sim"))]
    pub(crate) fn simulator_credit_rule_disagrees(&self) -> bool {
        self.sim_faults.simulator_credit_rule_disagrees
    }

}

fn effective_poll_interval(src: &DataSource, global_poll_ms: u64) -> Duration {
    match src {
        DataSource::FoxessCloud { poll_ms, .. } => Duration::from_millis(
            poll_ms
                .unwrap_or(FOXESS_POLL_FLOOR_MS)
                .max(FOXESS_POLL_FLOOR_MS),
        ),
        _ => Duration::from_millis(global_poll_ms),
    }
}

/// Octopus sessions are announced well ahead of time. Fifteen minutes is both
/// the default cadence and a hard floor, regardless of where config was edited.
fn effective_octopus_poll_interval(policy: &FlexPolicy) -> Duration {
    Duration::from_millis(
        policy
            .poll_ms
            .unwrap_or(OCTOPUS_POLL_FLOOR_MS)
            .max(OCTOPUS_POLL_FLOOR_MS),
    )
}

/// The model-map name a source decodes through (drives the change signature).
fn source_map_name(src: &DataSource) -> Option<&str> {
    match src {
        DataSource::ModbusTcp { map, .. } => Some(map),
        DataSource::Mqtt { map, .. } => Some(map),
        _ => None,
    }
}

/// Aborts the wrapped task on drop. Dropping a `PollTask` out of the running
/// map is how `reconcile()` cancels work — no shutdown channel.
struct AbortOnDrop(JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct PollTask {
    /// Signature of (source + resolved model map + effective poll interval +
    /// alert thresholds); restart when any of them changes.
    sig: String,
    /// Per-unit edge state. Keeping it inside the keyed poll entry means a
    /// removed unit drops its state; a same-key task restart deliberately reuses it.
    active_alerts: Arc<Mutex<BTreeSet<AlertCode>>>,
    _handle: AbortOnDrop,
}

struct OctopusPollTask {
    /// Signature of global config + per-site policy + FoxESS control target +
    /// effective cadence. Any edit restarts only this site's event loop.
    sig: String,
    client: Arc<dyn FlexEventSource>,
    _handle: AbortOnDrop,
    _watchdog: AbortOnDrop,
    _breaker: AbortOnDrop,
}

struct OctopusUnit {
    site: String,
    provider_kind: String,
    policy: FlexPolicy,
    octopus_config: Option<crate::domain::OctopusSiteCfg>,
    poll: Duration,
    control: Option<Arc<dyn SchedulerControl>>,
    sig: String,
    /// Lets the call-site test stop after startup, before the first fetch.
    #[cfg(test)]
    startup_result: Option<Arc<Mutex<Option<Vec<String>>>>>,
}

impl OctopusUnit {
    fn new(site: &Site) -> Option<Self> {
        let policy = site.flex_policy()?.clone();
        let kind = site.energy_provider.as_ref().map_or("octopus", |plugin| plugin.kind.as_str());
        let poll = effective_octopus_poll_interval(&policy);
        let target = SchedulerControlFactory::target(site);
        let control = target.and_then(SchedulerControlFactory::build);
        let sig = serde_json::to_string(&(
            &site.octopus, &site.energy_provider, target.map(|inverter| (&inverter.id, &inverter.source)),
            poll.as_millis(),
        )).unwrap_or_default();
        Some(Self {
            site: site.id.clone(),
            provider_kind: kind.into(),
            policy,
            octopus_config: site.octopus.clone(),
            poll,
            control,
            sig,
            #[cfg(test)]
            startup_result: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct DurableOctopusEvent {
    pub(crate) end_ms: i64,
    /// Local midnight immediately after the event's local day. A FoxESS group
    /// has no date and repeats daily, so this is a hard safety deadline.
    #[serde(default)]
    pub(crate) cleanup_deadline_ms: i64,
    #[serde(default)]
    pub(crate) joined: bool,
    /// Retain booking evidence through its local ISO week, even after cleanup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    happy_hour: Option<HappyHourBookingState>,
    #[serde(default)]
    pub(crate) schedule_decided: bool,
    /// A dry-run decision is evidence only. It must be revisited when writes
    /// are enabled, otherwise the dry-run gate permanently poisons live work.
    #[serde(default)]
    pub(crate) decided_dry_run: bool,
    /// A terminal cleanup hand-off/removal prevents re-decision until the
    /// event has ended. It is deliberately retained across a process restart.
    #[serde(default)]
    pub(crate) cleanup_terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) receipt: Option<SchedulerReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) refusal: Option<OctopusRefusal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) write_failure: Option<OctopusWriteFailure>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct HappyHourBookingState {
    start_ms: i64,
    #[serde(default)]
    withheld_logged: bool,
    #[serde(default)]
    confirmed_logged: bool,
    /// A withdrawn, previously confirmed booking is an owner opt-out. Keep
    /// this fence across cleanup/restarts so auto-join cannot buy it again.
    #[serde(default)]
    cancelled: bool,
}

/// Append-only ownership evidence for every automation scheduler write.  It is
/// deliberately outside the event cache: losing an Octopus event must not make
/// a dateless inverter group invisible to the watchdog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct AutomationLedgerEntry {
    event_code: String,
    event_local_date: String,
    event_end_ms: i64,
    #[serde(default)]
    event: Option<FlexEvent>,
    booked: bool,
    receipt: SchedulerReceipt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MeterSource {
    GridConsumption,
    GridConsumptionPower,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MeterSample {
    at_ms: i64,
    counter_kwh: Option<f64>,
    power_kw: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PaidImportSample {
    at_ms: i64,
    kwh: f64,
}

/// Persisted circuit-breaker state. A trip is intentionally sticky: config
/// cannot re-enable live scheduling and a process restart cannot erase it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct MoneyBreakerState {
    #[serde(default)]
    pub(crate) tripped: bool,
    #[serde(default)]
    pub(crate) tripped_at_ms: Option<i64>,
    #[serde(default)]
    pub(crate) cleanup_retry_after_ms: Option<i64>,
    #[serde(default)]
    pub(crate) cleanup_failures: u32,
    #[serde(default)]
    pub(crate) reason: Option<String>,
    #[serde(default)]
    pub(crate) paid_kwh: f64,
    #[serde(default)]
    pub(crate) max_paid_kwh: f64,
    #[serde(default)]
    pub(crate) paid_cost_gbp: f64,
    /// Snapshot at the sticky trip edge. The rolling values above may age out
    /// while guarded-observe is active, but the owner must still see what
    /// caused the trip until they explicitly reset it.
    #[serde(default)]
    pub(crate) trip_paid_kwh: f64,
    #[serde(default)]
    pub(crate) trip_paid_cost_gbp: f64,
    #[serde(default)]
    pub(crate) meter_source: Option<MeterSource>,
    #[serde(default)]
    last_meter: Option<MeterSample>,
    #[serde(default)]
    paid_samples: Vec<PaidImportSample>,
    #[serde(default)]
    credited_by_event: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct OctopusWriteFailure {
    pub(crate) message: String,
    pub(crate) first_ms: i64,
    pub(crate) last_ms: i64,
    pub(crate) attempts: u64,
}

pub(crate) type SiteOctopusState = BTreeMap<String, DurableOctopusEvent>;
pub(crate) type OctopusEventCache = Arc<RwLock<HashMap<String, Result<Vec<FlexEvent>, String>>>>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DurableOctopusState {
    #[serde(default)]
    sites: BTreeMap<String, SiteOctopusState>,
    /// Foreign group observations are separate from Octopus events because
    /// they have no receipt of ours and must survive event-record expiry.
    #[serde(default)]
    scheduler_observations: BTreeMap<String, SchedulerObservationState>,
    #[serde(default)]
    automation_ledger: BTreeMap<String, Vec<AutomationLedgerEntry>>,
    #[serde(default)]
    money_breakers: BTreeMap<String, MoneyBreakerState>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SchedulerObservationState {
    #[serde(default)]
    previous_foreign_groups: Vec<serde_json::Value>,
    #[serde(default)]
    missing_foreign_groups: Vec<serde_json::Value>,
}

pub(crate) struct OctopusStateStore {
    path: PathBuf,
    state: Mutex<DurableOctopusState>,
}

impl OctopusStateStore {
    pub(crate) fn load(path: PathBuf) -> anyhow::Result<Self> {
        let state = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // If this file is lost, there is no receipt proving ownership.
                // Scheduler cleanup will therefore refuse to remove an unproven
                // group; an overlapping re-add is also rejected. That can
                // leave a group for manual review, which is the safe direction.
                DurableOctopusState::default()
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            state: Mutex::new(state),
        })
    }

    pub(crate) fn site(&self, site: &str) -> SiteOctopusState {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .sites
            .get(site)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn update_site<F>(&self, site: &str, update: F) -> anyhow::Result<()>
    where
        F: FnOnce(&mut SiteOctopusState),
    {
        let mut current = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = current.clone();
        update(next.sites.entry(site.to_owned()).or_default());
        if next.sites.get(site).is_some_and(BTreeMap::is_empty) {
            next.sites.remove(site);
        }
        write_octopus_state(&self.path, &next)?;
        *current = next;
        Ok(())
    }

    fn scheduler_warnings(&self, site: &str) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .scheduler_observations
            .get(site)
            .map(|state| {
                state
                    .missing_foreign_groups
                    .iter()
                    .map(scheduler_group_label)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn update_scheduler_observation<F>(&self, site: &str, update: F) -> anyhow::Result<()>
    where
        F: FnOnce(&mut SchedulerObservationState),
    {
        let mut current = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = current.clone();
        update(
            next.scheduler_observations
                .entry(site.to_owned())
                .or_default(),
        );
        write_octopus_state(&self.path, &next)?;
        *current = next;
        Ok(())
    }

    fn append_ledger(&self, site: &str, entry: AutomationLedgerEntry) -> anyhow::Result<()> {
        let mut current = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = current.clone();
        let ledger = next.automation_ledger.entry(site.to_owned()).or_default();
        if !ledger.iter().any(|existing| existing == &entry) {
            ledger.push(entry);
        }
        write_octopus_state(&self.path, &next)?;
        *current = next;
        Ok(())
    }

    pub(crate) fn money_breaker(&self, site: &str) -> MoneyBreakerState {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .money_breakers
            .get(site)
            .cloned()
            .unwrap_or_default()
    }

    fn update_money_breaker<F>(&self, site: &str, update: F) -> anyhow::Result<()>
    where
        F: FnOnce(&mut MoneyBreakerState),
    {
        let mut current = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = current.clone();
        update(next.money_breakers.entry(site.to_owned()).or_default());
        write_octopus_state(&self.path, &next)?;
        *current = next;
        Ok(())
    }

    fn reset_money_breaker(&self, site: &str) -> anyhow::Result<MoneyBreakerState> {
        self.update_money_breaker(site, |breaker| {
            let last_meter = breaker.last_meter.clone();
            *breaker = MoneyBreakerState {
                last_meter,
                ..MoneyBreakerState::default()
            };
        })?;
        Ok(self.money_breaker(site))
    }

    fn money_breaker_status(&self, site: &str) -> MoneyBreakerStatus {
        let breaker = self.money_breaker(site);
        MoneyBreakerStatus {
            armed: !breaker.tripped,
            tripped: breaker.tripped,
            reason: breaker.reason,
            tripped_at_ms: breaker.tripped_at_ms,
            paid_kwh: if breaker.tripped {
                breaker.trip_paid_kwh
            } else {
                breaker.paid_kwh
            },
            paid_cost_gbp: if breaker.tripped {
                breaker.trip_paid_cost_gbp
            } else {
                breaker.paid_cost_gbp
            },
            meter_source: breaker.meter_source.map(|source| match source {
                MeterSource::GridConsumption => "grid_consumption".into(),
                MeterSource::GridConsumptionPower => "grid_consumption_power".into(),
            }),
        }
    }

    fn ledger(&self, site: &str) -> Vec<AutomationLedgerEntry> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .automation_ledger
            .get(site)
            .cloned()
            .unwrap_or_default()
    }
}

fn scheduler_group_label(group: &serde_json::Value) -> String {
    let number = |key| group[key].as_u64().unwrap_or_default();
    format!(
        "{} {:02}:{:02}–{:02}:{:02}",
        group["workMode"].as_str().unwrap_or("unknown"),
        number("startHour"),
        number("startMinute"),
        number("endHour"),
        number("endMinute")
    )
}

fn write_octopus_state(path: &Path, state: &DurableOctopusState) -> anyhow::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_WRITE: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(state)?;
    // A fixed `with_extension("json.tmp")` can be another site's real state
    // file, or collide with the scratch path for a different extension. Keep
    // the full destination name and reserve a unique sibling exclusively.
    let (tmp, mut file) = loop {
        let sequence = NEXT_WRITE.fetch_add(1, Ordering::Relaxed);
        let mut name = path.as_os_str().to_os_string();
        name.push(format!(".{}.{sequence}.tmp", std::process::id()));
        let tmp = PathBuf::from(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };
    let result = (|| {
        writeln!(file, "{text}")?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result.map_err(Into::into)
}

#[derive(Debug, Clone)]
struct EventDecision {
    event: FlexEvent,
    intent: Result<ScheduleIntent, String>,
    commitment: Option<EventCommitment>,
    schedule: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventCommitment {
    Join,
    Book,
}

impl EventCommitment {
    fn operation(self) -> &'static str {
        match self {
            Self::Join => "join",
            Self::Book => "book",
        }
    }
}

/// Consecutive same-operation refusals are retried hourly, then with a capped
/// exponential backoff. This is separate from transport retry pacing.
fn refusal_backoff(attempts: u64) -> Duration {
    let shifts = attempts.saturating_sub(1).min(3) as u32;
    Duration::from_secs(60 * 60)
        .saturating_mul(1_u32 << shifts)
        .min(REFUSAL_BACKOFF_CAP)
}

fn refusal_allows_attempt(refusal: Option<&OctopusRefusal>, operation: &str, now_ms: i64) -> bool {
    let Some(refusal) = refusal.filter(|refusal| refusal.operation == operation) else {
        return true;
    };
    let retry_at = refusal
        .last_ms
        .saturating_add(refusal_backoff(refusal.attempts).as_millis() as i64);
    now_ms >= retry_at
}

/// Write retries are intentionally shorter than Octopus booking retries: a
/// dateless FoxESS group is only useful on this event's local day.
fn write_failure_backoff(attempts: u64) -> Duration {
    let shifts = attempts.saturating_sub(1).min(2) as u32;
    Duration::from_secs(15 * 60)
        .saturating_mul(1_u32 << shifts)
        .min(Duration::from_secs(60 * 60))
}

fn write_failure_allows_attempt(
    failure: Option<&OctopusWriteFailure>,
    now_ms: i64,
    end_ms: i64,
) -> bool {
    now_ms <= end_ms
        && failure.is_none_or(|failure| {
            now_ms
                >= failure
                    .last_ms
                    .saturating_add(write_failure_backoff(failure.attempts).as_millis() as i64)
        })
}

fn octopus_tick_succeeded(fetch_succeeded: bool, failures: &[String]) -> bool {
    fetch_succeeded && failures.is_empty()
}

fn is_octopus_refusal(error: &FlexMutationError) -> bool {
    error.error_code.is_some()
}

#[derive(Debug, Clone)]
struct CleanupDecision {
    event_code: String,
    receipt: Option<SchedulerReceipt>,
    past_deadline: bool,
    booking_cancelled: bool,
}

#[derive(Debug, Clone, Default)]
struct OctopusTickPlan {
    events: Vec<EventDecision>,
    cleanup: Vec<CleanupDecision>,
}

/// The externally visible result of one real Octopus polling iteration. Sleep,
/// retry backoff, and warning cadence deliberately remain with the production
/// loop around this function.
#[derive(Debug, Clone)]
pub(crate) struct OctopusTickOutcome {
    pub(crate) failures: Vec<String>,
    pub(crate) fetch_succeeded: bool,
}

/// Pure policy/state transition for one tick. Network and filesystem effects
/// are performed later, in this exact account-commitment -> schedule -> cleanup order.
#[cfg(test)]
fn decide_octopus_tick(
    events: &[FlexEvent],
    policy: &OctopusSiteCfg,
    now_ms: i64,
    prior: &SiteOctopusState,
) -> OctopusTickPlan {
    decide_octopus_tick_with_context(
        events,
        policy,
        now_ms,
        prior,
        &OctopusTickContext::default(),
        ProviderCapabilities {
            requires_join: true,
            supports_booking: true,
            weekly_booking_limit: Some(policy.max_happy_hours_per_weekend),
            ..Default::default()
        },
    )
}

fn decide_octopus_tick_with_context(
    events: &[FlexEvent],
    policy: &FlexPolicy,
    now_ms: i64,
    prior: &SiteOctopusState,
    context: &OctopusTickContext,
    capabilities: ProviderCapabilities,
) -> OctopusTickPlan {
    let cleanup = prior
        .iter()
        .filter_map(|(event_code, state)| cleanup_decision(event_code, state, now_ms))
        .collect();
    // Count the union by event code before removing ended events. Durable
    // metadata also covers booked hours omitted from a later API listing.
    let mut booked = BTreeMap::new();
    for (code, state) in prior.iter().filter(|(_, state)| state.joined) {
        if let Some(booking) = &state.happy_hour {
            booked.insert(code.clone(), booking.start_ms);
        }
    }
    for event in events.iter().filter(|event| event.kind.participation() == FlexParticipation::CapacityBooking) {
        if event.joined || prior.get(event.state_key().as_ref()).is_some_and(|state| state.joined) {
            booked.insert(event.state_key().into_owned(), event.start_ms);
        }
    }
    let mut booked_per_week = BTreeMap::<_, u32>::new();
    for start_ms in booked.values() {
        if let Some(week) = happy_hour_week(*start_ms, &policy.timezone) {
            *booked_per_week.entry(week).or_default() += 1;
        }
    }
    let mut ordered = events.iter().enumerate().collect::<Vec<_>>();
    ordered.sort_by_key(|(_, event)| std::cmp::Reverse(event.start_ms));
    let mut decisions = ordered
        .into_iter()
        .filter(|(_, event)| event.end_ms > now_ms)
        .map(|(index, event)| {
            let previous = prior.get(event.state_key().as_ref());
            let mut event = event.clone();
            event.refresh_confirmation();
            let participation = event.kind.participation();
            let needs_join = capabilities.requires_join && matches!(
                participation, FlexParticipation::Join | FlexParticipation::ProviderDefault
            );
            let booked_by_provider = participation == FlexParticipation::ProviderDefault
                && capabilities.supports_booking && !capabilities.requires_join;
            let needs_booking = participation == FlexParticipation::CapacityBooking || booked_by_provider;
            let booking_cancelled = needs_booking
                && previous.and_then(|state| state.happy_hour.as_ref())
                    .is_some_and(|booking| booking.cancelled);
            if booking_cancelled {
                event.joined = false;
            } else if needs_join || needs_booking {
                event.joined |= previous.is_some_and(|state| state.joined);
            }
            let commitment = if event.joined || !policy.auto_join || booking_cancelled {
                None
            } else if capabilities.supports_booking
                && needs_booking
                && matches!(event.capacity_status, FlexCapacityStatus::Available | FlexCapacityStatus::Low)
                && (!booked_by_provider || event.start_ms > now_ms)
            {
                Some(EventCommitment::Book)
            } else if needs_join {
                Some(EventCommitment::Join)
            } else {
                None
            };
            let commitment = commitment.filter(|commitment| {
                // Octopus already refuses late joins. Booking remains eligible until
                // its event ends, but a Saving Session join must never be sent late.
                !matches!(commitment, EventCommitment::Join) || event.start_ms > now_ms
            });
            let commitment = commitment.filter(|commitment| {
                previous.is_none_or(|state| {
                    refusal_allows_attempt(state.refusal.as_ref(), commitment.operation(), now_ms)
                })
            });
            let commitment = commitment.filter(|commitment| {
                if *commitment != EventCommitment::Book || booked_by_provider {
                    return true;
                }
                let Some(week) = happy_hour_week(event.start_ms, &policy.timezone) else {
                    return false;
                };
                let count = booked_per_week.entry(week).or_default();
                if capabilities.weekly_booking_limit.is_some_and(|limit| *count >= limit)
                    || booked.contains_key(event.state_key().as_ref()) {
                    return false;
                }
                *count += 1;
                booked.insert(event.state_key().into_owned(), event.start_ms);
                true
            });
            let intent = event_to_schedule(&event, policy).map_err(|error| error.to_string());
            let can_schedule = if needs_booking {
                event.confirmed_upstream()
            } else {
                !needs_join || event.joined || commitment.is_some()
            };
            let schedule = can_schedule
                && !booking_cancelled
                && context.planner_write_gate_open(event.start_ms, now_ms, &policy.timezone)
                && previous.is_none_or(|state| {
                    // Legacy state has no `decided_dry_run` field.  Serde
                    // defaults that absent field to false, which used to make
                    // an old dry-run decision with no receipt look live and
                    // permanently suppress its first real write.  A modern
                    // live decision always has a receipt; a modern dry-run
                    // decision explicitly carries `decided_dry_run`.
                    let has_decision_evidence = state.receipt.is_some() || state.decided_dry_run;
                    let decided_live = state.schedule_decided
                        && has_decision_evidence
                        && !(state.decided_dry_run && !policy.dry_run);
                    // A durable provisional receipt is written just before a
                    // FoxESS request. If that request/verification fails, keep
                    // the receipt for crash-safe adoption/cleanup but let the
                    // typed failure ladder retry it. A retry that discovers a
                    // successful prior write becomes AlreadyPresent.
                    let retrying_failed_write = state.write_failure.is_some()
                        && write_failure_allows_attempt(
                            state.write_failure.as_ref(),
                            now_ms,
                            event.end_ms,
                        );
                    !state.cleanup_terminal
                        && if state.write_failure.is_some() {
                            // A recorded FoxESS failure owns the retry path.
                            // Do not let the ordinary undecided branch bypass
                            // its 15/30/60-minute ladder.
                            retrying_failed_write
                        } else {
                            !decided_live && state.receipt.is_none()
                        }
                })
                && matches!(&intent, Ok(ScheduleIntent::Group(_)));
            (index, EventDecision {
                event,
                intent,
                commitment,
                schedule,
            })
        })
        .collect::<Vec<_>>();
    // Allocate Happy Hours latest-first; consumers retain API output order.
    decisions.sort_by_key(|(index, _)| *index);
    let events = decisions.into_iter().map(|(_, decision)| decision).collect();
    OctopusTickPlan { events, cleanup }
}

fn happy_hour_week(start_ms: i64, timezone: &str) -> Option<(i32, u32)> {
    let timezone = Tz::from_str(timezone).ok()?;
    let week = Utc.timestamp_millis_opt(start_ms).single()?
        .with_timezone(&timezone).date_naive().iso_week();
    Some((week.year(), week.week()))
}

/// Pure receipt-cleanup decision. Legacy receipts have no write-day deadline,
/// so their recorded event end remains the conservative cleanup trigger.
fn cleanup_decision(
    event_code: &str,
    state: &DurableOctopusEvent,
    now_ms: i64,
) -> Option<CleanupDecision> {
    if state.cleanup_terminal {
        return None;
    }
    let deadline_due = state.cleanup_deadline_ms > 0 && state.cleanup_deadline_ms <= now_ms;
    let booking_cancelled = state.happy_hour.as_ref().is_some_and(|booking| booking.cancelled);
    if state.end_ms > now_ms && !deadline_due && !booking_cancelled {
        return None;
    }
    Some(CleanupDecision {
        event_code: event_code.to_owned(),
        receipt: state.receipt.clone(),
        past_deadline: deadline_due,
        booking_cancelled,
    })
}

/// The first instant of the next local day is the hard same-day deadline.
/// A timezone is validated with the site policy before an Octopus task starts.
fn same_day_cleanup_deadline_for_event(event_end_ms: i64, timezone: &str) -> Result<i64, String> {
    let timezone =
        Tz::from_str(timezone).map_err(|_| format!("unknown inverter timezone {timezone:?}"))?;
    let event_end = Utc
        .timestamp_millis_opt(event_end_ms)
        .single()
        .ok_or_else(|| "invalid scheduler event timestamp".to_string())?
        .with_timezone(&timezone);
    let next_day = event_end
        .date_naive()
        .succ_opt()
        .ok_or_else(|| "scheduler event date has no next day".to_string())?;
    timezone
        .with_ymd_and_hms(next_day.year(), next_day.month(), next_day.day(), 0, 0, 0)
        .single()
        .ok_or_else(|| "inverter timezone has no next local midnight".to_string())
        .map(|deadline| deadline.timestamp_millis())
}

/// A FoxESS group has no date and repeats daily, so it may only exist on the
/// inverter during the event's own local calendar day. Unknown zones fail
/// closed: booking can still proceed, but a potentially repeating write cannot.
fn write_window_open(event_start_ms: i64, now_ms: i64, timezone: &str) -> bool {
    let Ok(timezone) = Tz::from_str(timezone) else {
        return false;
    };
    let Some(event_start) = Utc.timestamp_millis_opt(event_start_ms).single() else {
        return false;
    };
    let Some(now) = Utc.timestamp_millis_opt(now_ms).single() else {
        return false;
    };
    event_start.with_timezone(&timezone).date_naive() == now.with_timezone(&timezone).date_naive()
}

/// Independent L1 admission check.  It intentionally repeats the temporal
/// safety condition rather than trusting `decide_octopus_tick` to have done so.
fn guard_automation_write(
    group: &crate::domain::IntendedScheduleGroup,
    event: &FlexEvent,
    _booked: bool,
    policy: &FlexPolicy,
    now_ms: i64,
) -> Result<(), String> {
    if !write_window_open(event.start_ms, now_ms, &policy.timezone) {
        return Err("event is not on the inverter-local current date".into());
    }
    let timezone = Tz::from_str(&policy.timezone).map_err(|_| "unknown inverter timezone")?;
    let start = Utc
        .timestamp_millis_opt(event.start_ms)
        .single()
        .ok_or("invalid event start")?
        .with_timezone(&timezone);
    let end = Utc
        .timestamp_millis_opt(event.end_ms)
        .single()
        .ok_or("invalid event end")?
        .with_timezone(&timezone);
    let event_start_minute = start.hour() as u16 * 60 + start.minute() as u16;
    let event_end_minute = end.hour() as u16 * 60 + end.minute() as u16;
    let group_start_minute = group.start_hour as u16 * 60 + group.start_minute as u16;
    let group_end_minute = group.end_hour as u16 * 60 + group.end_minute as u16;
    // FoxESS includes its end minute, while Octopus excludes the event end.
    // Consequently an 11:00–12:00 event permits an 11:59 group end, but not
    // 12:00 (which would run through 12:00:59).
    if event.kind.participation() != FlexParticipation::ProviderDefault
        && (group_start_minute < event_start_minute || group_end_minute >= event_end_minute)
    {
        return Err("scheduler group is not wholly inside its event window".into());
    }
    if now_ms >= event.end_ms
        || event.end_ms <= event.start_ms
        || start.date_naive() != (end - chrono::Duration::milliseconds(1)).date_naive()
    {
        return Err("event has expired or crosses inverter-local midnight".into());
    }
    if group.start_hour > 23 || group.end_hour > 23
        || group.start_minute > 59 || group.end_minute > 59
        || group_end_minute < group_start_minute
    {
        return Err("scheduler group has invalid time bounds".into());
    }
    if event.kind.participation() == FlexParticipation::ProviderDefault {
        let exclusive_end_ms = if group.work_mode == crate::domain::WorkMode::ForceCharge {
            crate::domain::cap_charge_window_end_ms(
                event.start_ms, event.end_ms, policy.charge_power_w, policy.free_import_cap_kwh,
            )
        } else {
            event.end_ms
        };
        let local_end = Utc.timestamp_millis_opt(exclusive_end_ms).single()
            .ok_or("invalid event end")?.with_timezone(&timezone);
        let partial_start_minute = start.second() != 0 || start.nanosecond() != 0;
        let upper_minute = if local_end.date_naive() == start.date_naive() {
            local_end.hour() as u16 * 60 + local_end.minute() as u16
        } else {
            24 * 60
        };
        if group_start_minute < event_start_minute + u16::from(partial_start_minute)
            || group_end_minute >= upper_minute
        {
            return Err("scheduler group extends outside complete event minutes or the import cap".into());
        }
    }
    match group.work_mode {
        crate::domain::WorkMode::ForceCharge => {
            if event.kind.safety_class() == FlexSafetyClass::DemandTurnDown {
                return Err("TURN_DOWN may never use ForceCharge".into());
            }
            if event.kind.safety_class() != FlexSafetyClass::ImportIncentive || !event.confirmed_upstream() {
                return Err("ForceCharge requires an upstream-confirmed import incentive".into());
            }
        }
        crate::domain::WorkMode::ForceDischarge
            if !group.fd_pwr.is_some_and(|power| power.is_finite() && power > 0.0)
                || !group.fd_soc.is_some_and(|floor| (0.0..=100.0).contains(&floor))
                || group.fd_pwr != policy.discharge_power_w
                || group.fd_soc != policy.discharge_floor_soc_pct =>
        {
            return Err("ForceDischarge requires configured discharge power and a discharge floor SoC".into());
        }
        _ => {}
    }
    Ok(())
}

fn append_automation_ledger(
    state: &OctopusStateStore,
    site: &str,
    event_code: &str,
    event: &FlexEvent,
    policy: &FlexPolicy,
    receipt: SchedulerReceipt,
) -> anyhow::Result<()> {
    let timezone =
        Tz::from_str(&policy.timezone).map_err(|_| anyhow::anyhow!("unknown inverter timezone"))?;
    let date = Utc
        .timestamp_millis_opt(event.start_ms)
        .single()
        .ok_or_else(|| anyhow::anyhow!("invalid event start"))?
        .with_timezone(&timezone)
        .date_naive()
        .to_string();
    state.append_ledger(
        site,
        AutomationLedgerEntry {
            event_code: event_code.to_owned(),
            event_local_date: date,
            event_end_ms: event.end_ms,
            event: Some(event.clone()),
            booked: event.joined,
            receipt,
        },
    )
}

/// One pollable telemetry unit — an inverter's own source, or a battery's
/// source. Carries a stable task key (`site::inverter` or
/// `site::inverter::battery`) and a restart signature covering all poll inputs.
struct Unit {
    key: String,
    site: String,
    inverter: String,
    battery: Option<String>,
    source: DataSource,
    poll: Duration,
    alert_thresholds: AlertThresholds,
    sig: String,
}

impl Unit {
    fn new(
        site: &str,
        inverter: &str,
        battery: Option<&str>,
        source: &DataSource,
        models: &BTreeMap<String, ModelMap>,
        global_poll_ms: u64,
        alert_thresholds: &AlertThresholds,
    ) -> Self {
        let key = match battery {
            Some(b) => format!("{site}::{inverter}::{b}"),
            None => format!("{site}::{inverter}"),
        };
        let map = source_map_name(source).and_then(|name| models.get(name));
        let poll = effective_poll_interval(source, global_poll_ms);
        let sig = serde_json::to_string(&(source, &map, poll.as_millis(), alert_thresholds))
            .unwrap_or_default();
        Self {
            key,
            site: site.to_string(),
            inverter: inverter.to_string(),
            battery: battery.map(str::to_string),
            source: source.clone(),
            poll,
            alert_thresholds: alert_thresholds.clone(),
            sig,
        }
    }
}

#[derive(Default)]
struct Running {
    stopped: bool,
    cost: HashMap<String, cost_ledger::LedgerTask>,
    polls: HashMap<String, PollTask>, // key = "site::inverter[::battery]"
    octopus: HashMap<String, OctopusPollTask>, // key = site id
}

/// Owns the live config, the WS publisher, the persistence store, and the set
/// of running tasks. Implements `ConfigService` for the REST adapter.
pub struct Supervisor {
    cfg: Arc<RwLock<AppConfig>>,
    api: WsApi,
    store: Arc<dyn ConfigStore>,
    history: Option<Arc<dyn HistoryStore>>,
    notifications: NotificationDispatcher,
    instance: InstanceMode,
    octopus_events: OctopusEventCache,
    /// One store per resolved `state_path`. Sites sharing a path share a store
    /// instance, so the single-writer, per-site-keyed state file is preserved.
    octopus_state: Mutex<HashMap<PathBuf, Arc<OctopusStateStore>>>,
    running: Mutex<Running>,
    data_dir: PathBuf,
    #[cfg(test)]
    control_override: Option<Arc<dyn SchedulerControl>>,
    #[cfg(test)]
    octopus_factory: Option<TestOctopusFactory>,
    #[cfg(test)]
    unavailable_mutations: Arc<Mutex<usize>>,
}

/// Resolve aliases before choosing the single writer. The file need not exist
/// yet, but its parent must; readers never create directories as a side effect.
fn resolved_octopus_state_path(path: &Path) -> anyhow::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // A dangling symlink has no stable destination to share safely.
            anyhow::ensure!(std::fs::symlink_metadata(path).is_err(), "Octopus state path has no resolvable target");
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let name = path.file_name().ok_or_else(|| anyhow::anyhow!("Octopus state path has no file name"))?;
            Ok(std::fs::canonicalize(parent)?.join(name))
        }
        Err(error) => Err(error.into()),
    }
}

impl Supervisor {
    pub fn new(
        cfg: Arc<RwLock<AppConfig>>,
        api: WsApi,
        store: Arc<dyn ConfigStore>,
        history: Option<Arc<dyn HistoryStore>>,
        notifications: NotificationDispatcher,
        instance: InstanceMode,
    ) -> Self {
        Self {
            cfg,
            api,
            store,
            history,
            notifications,
            instance,
            octopus_events: Arc::new(RwLock::new(HashMap::new())),
            octopus_state: Mutex::new(HashMap::new()),
            running: Mutex::new(Running::default()),
            data_dir: PathBuf::new(),
            #[cfg(test)]
            control_override: None,
            #[cfg(test)]
            octopus_factory: None,
            #[cfg(test)]
            unavailable_mutations: Arc::default(),
        }
    }

    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = data_dir;
        self
    }

    pub async fn stop(&self) {
        let old = {
            let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::replace(&mut *running, Running { stopped: true, ..Running::default() })
        };
        let mut tasks: Vec<_> = old.polls.into_values().map(|task| task._handle)
            .chain(old.octopus.into_values().flat_map(|task| [task._handle, task._watchdog, task._breaker]))
            .chain(old.cost.into_values().map(|task| task._handle))
            .collect();
        for task in &tasks {
            task.0.abort();
        }
        for task in &mut tasks {
            let _ = (&mut task.0).await;
        }
    }

    fn state_path(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        // Older configurations serialized the original config-directory default.
        let path = if self.data_dir.as_os_str().is_empty() {
            path
        } else {
            path.strip_prefix("config").ok()
                .filter(|relative| relative.file_name().is_some_and(|name| name.to_string_lossy().starts_with("octopus-state")))
                .unwrap_or(path)
        };
        self.data_dir.join(path)
    }

    fn octopus_state_store(&self, path: &str) -> anyhow::Result<Arc<OctopusStateStore>> {
        let configured = Path::new(path);
        let path = self.state_path(path);
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
            if !self.data_dir.as_os_str().is_empty() && !configured.is_absolute() && !path.try_exists()? {
                self.import_legacy_state(configured, &path, parent)?;
            }
        }
        let path = resolved_octopus_state_path(&path)?;
        let mut stores = self
            .octopus_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(store) = stores.get(&path) {
            return Ok(Arc::clone(store));
        }
        let store = Arc::new(OctopusStateStore::load(path.clone())?);
        stores.insert(path, Arc::clone(&store));
        Ok(store)
    }

    // Retain scheduler receipts when an existing relative state path moves to
    // the data directory. Leave the source intact and never replace live state.
    fn import_legacy_state(&self, configured: &Path, destination: &Path, parent: &Path) -> anyhow::Result<()> {
        let mut candidates = vec![configured.to_owned()];
        if let Some(dir) = self.store.config_path().and_then(|path| path.parent().map(Path::to_owned)) {
            let relative = configured.strip_prefix("config").unwrap_or(configured);
            candidates.push(dir.join(relative));
        }
        if configured.components().count() == 1
            && configured.file_name().is_some_and(|name| name.to_string_lossy().starts_with("octopus-state"))
        {
            candidates.push(Path::new("config").join(configured));
        }
        for old in candidates {
            let mut source = match std::fs::File::open(&old) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            std::io::copy(&mut source, temp.as_file_mut())?;
            temp.as_file().sync_all()?;
            match temp.persist_noclobber(destination) {
                Ok(_) => tracing::info!(from = %old.display(), to = %destination.display(), "Copied legacy Octopus state"),
                Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {},
                Err(error) => return Err(error.error.into()),
            }
            break;
        }
        Ok(())
    }

    /// The loaded store holding a site's durable Octopus state, resolved through
    /// that site's own `state_path`. `None` before the site's loop has loaded it,
    /// or when the site has no Octopus block.
    fn octopus_store_for_site(&self, site: &str) -> Option<Arc<OctopusStateStore>> {
        let path = {
            let cfg = self.cfg.read().unwrap();
            cfg.sites
                .iter()
                .find(|s| s.id == site)?
                .flex_policy()?
                .state_path.clone()
        };
        let path = resolved_octopus_state_path(&self.state_path(&path)).ok()?;
        self.octopus_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&path)
            .map(Arc::clone)
    }

    /// Reconcile running tasks to match the current config. Idempotent: safe to
    /// call at startup and after every edit. All work here is synchronous
    /// (build + `tokio::spawn`) so the `running` lock is never held across await.
    pub fn reconcile(&self) {
        let mut running = self.running.lock().unwrap();
        self.reconcile_running(&mut running);
    }

    fn reconcile_running(&self, running: &mut Running) {
        if running.stopped {
            return;
        }
        let (global_poll_ms, alert_thresholds, sites, orphans, models) = {
            let cfg = self.cfg.read().unwrap();
            (
                cfg.server.poll_ms,
                cfg.alert_thresholds(),
                cfg.sites.clone(),
                cfg.orphans.clone(),
                cfg.models.clone(),
            )
        };

        // Desired poll set derived from configured sources. Legacy source-less
        // entries are deliberately ignored; only real sources create tasks.
        let mut desired_polls: Vec<Unit> = Vec::new();
        let groups = sites
            .iter()
            .map(|s| (s.id.as_str(), &s.inverters))
            .chain(std::iter::once((ORPHAN_SITE, &orphans)));
        for (site_id, inverters) in groups {
            for inv in inverters {
                if let Some(src) = &inv.source {
                    desired_polls.push(Unit::new(
                        site_id,
                        &inv.id,
                        None,
                        src,
                        &models,
                        global_poll_ms,
                        &alert_thresholds,
                    ));
                }
                for batt in &inv.batteries {
                    desired_polls.push(Unit::new(
                        site_id,
                        &inv.id,
                        Some(&batt.id),
                        &batt.source,
                        &models,
                        global_poll_ms,
                        &alert_thresholds,
                    ));
                }
            }
        }

        // Each site now carries its own Octopus block (api key, account, state
        // path). A site without one yields no unit, so no loop is spawned.
        let desired_octopus: Vec<_> = sites.iter()
            .filter_map(|site| OctopusUnit::new(site).map(|unit| (site, unit)))
            .collect();
        #[cfg(test)]
        let desired_octopus = desired_octopus.into_iter().map(|(site, mut unit)| {
            if let Some(control) = &self.control_override {
                unit.control = Some(control.clone());
            }
            (site, unit)
        }).collect::<Vec<_>>();

        // Poll tasks — drop removed, restart changed, spawn new.
        let desired_keys: HashSet<&String> = desired_polls.iter().map(|u| &u.key).collect();
        running.polls.retain(|key, _| {
            let keep = desired_keys.contains(key);
            if !keep {
                tracing::info!("hot-reload: stopping poll task {key}");
            }
            keep
        });
        for u in &desired_polls {
            match running.polls.get(&u.key) {
                Some(t) if t.sig == u.sig => continue, // unchanged — leave running
                Some(_) => {
                    tracing::info!("hot-reload: restarting {} (configuration changed)", u.key)
                }
                None => tracing::info!("hot-reload: starting poll task {}", u.key),
            }
            let src = match TelemetrySourceFactory::build(&u.source, &models, u.poll) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("{}: {e}", u.key);
                    running.polls.remove(&u.key); // drop any stale task
                    continue;
                }
            };
            let active_alerts = running
                .polls
                .get(&u.key)
                .map(|task| task.active_alerts.clone())
                .unwrap_or_else(|| Arc::new(Mutex::new(BTreeSet::new())));
            let handle = spawn_poll(
                u,
                src,
                self.api.publisher(),
                self.history.clone(),
                active_alerts.clone(),
            );
            running.polls.insert(
                u.key.clone(),
                PollTask {
                    sig: u.sig.clone(),
                    active_alerts,
                    _handle: AbortOnDrop(handle),
                },
            );
        }

        // Octopus event tasks are independently keyed per site. A missing site
        // policy yields no desired unit, so no client is built and no loop is
        // ever spawned.
        let desired_octopus_keys: HashSet<&String> =
            desired_octopus.iter().map(|(_, unit)| &unit.site).collect();
        running.octopus.retain(|site, _| {
            let keep = desired_octopus_keys.contains(site);
            if !keep {
                tracing::info!("hot-reload: stopping Octopus poll task {site}");
            }
            keep
        });
        self.octopus_events
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|site, _| desired_octopus_keys.contains(site));
        for (site, unit) in &desired_octopus {
            match running.octopus.get(&unit.site) {
                Some(task) if task.sig == unit.sig => continue,
                Some(_) => tracing::info!(
                    "hot-reload: restarting Octopus poll task {} (configuration changed)",
                    unit.site
                ),
                None => tracing::info!("hot-reload: starting Octopus poll task {}", unit.site),
            }
            // Each site resolves the store for its own `state_path`; sites that
            // share a path share one store instance. A store that cannot load
            // disables that one site's loops, not the others'.
            let octopus_store = match self.octopus_state_store(&unit.policy.state_path) {
                Ok(store) => store,
                Err(error) => {
                    tracing::warn!(
                        site = %unit.site,
                        path = %unit.policy.state_path,
                        %error,
                        "Octopus state unavailable; event loop disabled for this site"
                    );
                    self.octopus_events
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert(unit.site.clone(), Err(format!("state unavailable: {error}")));
                    running.octopus.remove(&unit.site);
                    continue;
                }
            };
            let built = if let Some(config) = &unit.octopus_config {
                let key = crate::adapters::site_secrets::stored_key(
                    self.octopus_secrets_path().as_deref(), &unit.site,
                );
                #[cfg(test)]
                if let Some(factory) = &self.octopus_factory {
                    factory(config, key)
                } else {
                    EnergyProviderFactory::octopus(&unit.site, config, key)
                }
                #[cfg(not(test))]
                EnergyProviderFactory::octopus(&unit.site, config, key)
            } else {
                let config = site.energy_provider.as_ref().expect("unit has a provider");
                EnergyProviderFactory::build(
                    &config.kind,
                    &toml::Value::Table(config.settings.clone()),
                    EnergyProviderContext { site_id: &unit.site, policy: &unit.policy, stored_key: None },
                )
            };
            let client: Arc<dyn FlexEventSource> = match built {
                Ok(client) => client,
                Err(error) => {
                    tracing::warn!(site = %unit.site, provider = %unit.provider_kind, %error, "energy provider unavailable");
                    self.octopus_events
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert(unit.site.clone(), Err(error.clone()));
                    Arc::new(UnavailableOctopusSource {
                        error,
                        was_octopus: unit.octopus_config.is_some(),
                        health: Mutex::default(),
                        #[cfg(test)]
                        mutations: Some(Arc::clone(&self.unavailable_mutations)),
                    })
                }
            };
            let handle = spawn_octopus_poll(
                unit,
                Arc::clone(&client),
                Arc::clone(&octopus_store),
                Arc::clone(&self.octopus_events),
                self.history.clone(),
                self.notifications.clone(),
            );
            // This deliberately has its own task and cadence: a broken event
            // planner must not suppress the hardware containment layer.
            let watchdog = match unit.control.clone() {
                Some(control) => spawn_scheduler_watchdog(
                    unit.site.clone(),
                    unit.policy.clone(),
                    control,
                    Arc::clone(&octopus_store),
                    self.history.clone(),
                    self.notifications.clone(),
                ),
                None => tokio::spawn(async {}),
            };
            let breaker = match unit.control.clone() {
                Some(control) => spawn_money_breaker(
                    unit.site.clone(),
                    unit.policy.clone(),
                    control,
                    Arc::clone(&octopus_store),
                    self.history.clone(),
                    self.notifications.clone(),
                ),
                None => tokio::spawn(async {}),
            };
            running.octopus.insert(
                unit.site.clone(),
                OctopusPollTask {
                    sig: unit.sig.clone(),
                    client,
                    _handle: AbortOnDrop(handle),
                    _watchdog: AbortOnDrop(watchdog),
                    _breaker: AbortOnDrop(breaker),
                },
            );
        }
        if let Some(history) = self.history.as_ref().filter(|h| h.cost_ledger_enabled()) {
            running.cost.retain(|id,_| sites.iter().any(|s| &s.id == id));
            for site in &sites {
                let source=running.octopus.get(&site.id).filter(|task| task.client.capabilities().has_tariffs).map(|t| Arc::clone(&t.client));
                // An integration update can replace a stored key without changing the config.
                // Follow the exact replacement client, retaining per-site ownership.
                let source_identity=source.as_ref().map(|s| Arc::as_ptr(s) as *const () as usize);
                let sig = serde_json::to_string(&(site.tariff.as_ref(),site.flex_policy(),&site.inverters,source_identity)).unwrap_or_default();
                if running.cost.get(&site.id).is_some_and(|t| t.sig == sig) { continue; }
                let events=self.octopus_store_for_site(&site.id).map(|s| s as Arc<dyn cost_ledger::LedgerEvents>);
                let job=cost_ledger::LedgerJob::new(site.clone(),Arc::clone(history),source,events);
                running.cost.insert(site.id.clone(),cost_ledger::LedgerTask { sig,_handle:AbortOnDrop(cost_ledger::spawn(job)) });
            }
        }
    }

    fn commit_config(&self, edit: impl FnOnce(&mut AppConfig)) -> Result<(), String> {
        // Serialize replacement and reconciliation so a concurrent reconcile
        // cannot apply an older configuration after a newer commit.
        let mut running = self.running.lock().unwrap();
        {
            let mut cfg = self.cfg.write().unwrap();
            let mut next = cfg.clone();
            edit(&mut next);
            self.store.save(&next).map_err(|error| error.to_string())?;
            *cfg = next;
        }
        self.reconcile_running(&mut running);
        Ok(())
    }
}

impl FlexEventReader for Supervisor {
    fn integration_health(&self, site: &str) -> crate::ports::OctopusHealth {
        self.running.lock().unwrap_or_else(|p| p.into_inner()).octopus.get(site)
            .map(|task| task.client.integration_health()).unwrap_or_default()
    }

    fn has_tariffs(&self, site: &str) -> bool {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
            .octopus.get(site).is_some_and(|task| task.client.capabilities().has_tariffs)
    }

    fn credits_for_site(&self, site: &str) -> Option<crate::ports::OctopusCredits> {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
            .octopus.get(site).filter(|task| task.client.capabilities().has_credits).and_then(|task| task.client.credits())
    }

    fn events_for_site(&self, site: &str) -> Result<Vec<FlexEvent>, String> {
        self.octopus_events
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(site)
            .cloned()
            .unwrap_or_else(|| Err("Octopus events have not been polled yet".into()))
    }

    fn octopus_refusal(&self, site: &str, event_code: &str) -> Option<OctopusRefusal> {
        self.octopus_store_for_site(site)
            .and_then(|state| state.site(site).remove(event_code))
            .and_then(|event| event.refusal)
    }

    fn scheduler_write_failure(&self, site: &str, event_code: &str) -> Option<String> {
        self.octopus_store_for_site(site)
            .and_then(|state| state.site(site).remove(event_code))
            .and_then(|event| event.write_failure.map(|failure| failure.message))
    }

    fn temporary_scheduler_groups(&self, site: &str) -> Vec<serde_json::Value> {
        let control = self.cfg.read().unwrap().sites.iter().find(|config| config.id == site)
            .and_then(SchedulerControlFactory::target)
            .and_then(SchedulerControlFactory::build);
        let Some(control) = control else { return Vec::new() };
        self.octopus_store_for_site(site)
            .map(|state| {
                state
                    .site(site)
                    .into_values()
                    .filter_map(|event| event.receipt)
                    .filter(|receipt| control.owns_receipt(receipt))
                    .map(|receipt| receipt.raw_group())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn scheduler_wipe_warnings(&self, site: &str) -> Vec<String> {
        self.octopus_store_for_site(site)
            .map(|state| state.scheduler_warnings(site))
            .unwrap_or_default()
    }

    fn money_breaker_status(&self, site: &str) -> Option<MoneyBreakerStatus> {
        self.octopus_store_for_site(site)
            .map(|state| state.money_breaker_status(site))
    }

    fn reset_money_breaker(&self, site: &str) -> Result<MoneyBreakerStatus, String> {
        let state = self
            .octopus_store_for_site(site)
            .ok_or_else(|| "Octopus state is not configured".to_owned())?;
        state
            .reset_money_breaker(site)
            .map_err(|error| error.to_string())?;
        Ok(state.money_breaker_status(site))
    }
}

impl ConfigService for Supervisor {
    fn octopus_secrets_path(&self) -> Option<PathBuf> {
        self.store.config_path().map(|path| path.with_file_name("site-secrets.toml"))
    }
    fn refresh_octopus_credentials(&self, site: &str) {
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        running.octopus.remove(site);
        self.reconcile_running(&mut running);
    }

    fn is_shadow(&self) -> bool { self.instance.is_shadow() }
    fn snapshot(&self) -> AppConfig {
        self.cfg.read().unwrap().clone()
    }

    fn commit_sites(&self, sites: Vec<Site>) -> Result<(), String> {
        self.commit_config(|cfg| cfg.sites = sites)
    }

    fn commit_topology(&self, sites: Vec<Site>, orphans: Vec<Inverter>) -> Result<(), String> {
        self.commit_config(|cfg| {
            cfg.sites = sites;
            cfg.orphans = orphans;
        })
    }

    fn commit_models(&self, models: BTreeMap<String, ModelMap>) -> Result<(), String> {
        self.commit_config(|cfg| cfg.models = models)
    }
}

/// Spawn one polling task for an inverter; returns its handle so the supervisor
/// can abort it on reconfigure. Read errors mark the inverter offline but keep
/// the task alive (sources reconnect internally).
fn spawn_poll(
    unit: &Unit,
    mut src: Box<dyn LiveTelemetrySource>,
    pubr: crate::adapters::ws_api::WsPub,
    history: Option<Arc<dyn HistoryStore>>,
    active_alerts: Arc<Mutex<BTreeSet<AlertCode>>>,
) -> JoinHandle<()> {
    let base_poll = unit.poll;
    let sid = unit.site.clone();
    let iid = unit.inverter.clone();
    let bid = unit.battery.clone();
    let alert_thresholds = unit.alert_thresholds.clone();
    tokio::spawn(async move {
        use crate::ports::WsPublisher;
        // Log label distinguishes a battery unit from its parent inverter.
        let label = match &bid {
            Some(b) => format!("{sid}/{iid}/{b}"),
            None => format!("{sid}/{iid}"),
        };
        let mut backoff = None;
        let mut last_fresh_ms = now_ms() as i64;
        loop {
            let (online, telemetry, read_error) = match src.read().await {
                Ok(t) => (true, t, None),
                Err(e) => (false, Telemetry::default(), Some(e)),
            };
            let snapshot = Snapshot {
                site: sid.clone(),
                inverter: iid.clone(),
                battery: bid.clone(),
                online,
                ts: now_ms(),
                telemetry,
            };
            let ts_ms = snapshot.ts as i64;
            if online && telemetry_has_usable_data(&snapshot.telemetry) {
                last_fresh_ms = ts_ms;
            }
            let evaluation = evaluate_with_coverage(
                &snapshot.telemetry,
                snapshot.online,
                ts_ms.saturating_sub(last_fresh_ms),
                &alert_thresholds,
            );
            let transitions = {
                let mut previous = active_alerts.lock().unwrap();
                detect_alert_edges(&mut previous, evaluation)
            };
            if let Some(history) = &history {
                history.record(HistPoint {
                    site: snapshot.site.clone(),
                    inverter: snapshot.inverter.clone(),
                    battery: snapshot.battery.clone(),
                    ts_ms: snapshot.ts as i64,
                    online: snapshot.online,
                    telemetry: snapshot.telemetry.clone(),
                });
                let device = snapshot
                    .battery
                    .as_deref()
                    .unwrap_or(&snapshot.inverter)
                    .to_string();
                for (code, active) in transitions {
                    history.record_alert(AlertRecord {
                        site: snapshot.site.clone(),
                        device: device.clone(),
                        code: code.code().to_string(),
                        severity: code.severity().code().to_string(),
                        message: code.message_for(&snapshot.telemetry),
                        active,
                        ts_ms,
                    });
                }
            }
            pubr.publish(snapshot);

            let (delay, next_backoff) = next_poll_delay(base_poll, backoff, online);
            if let Some(error) = read_error {
                if next_backoff != backoff {
                    tracing::warn!("{label} read failed: {error}; next retry in {delay:?}");
                }
            }
            backoff = next_backoff;
            tokio::time::sleep(delay).await;
        }
    })
}

/// Construction failures must leave receipt maintenance and containment alive.
struct UnavailableOctopusSource {
    error: String,
    was_octopus: bool,
    health: Mutex<crate::ports::OctopusHealth>,
    #[cfg(test)]
    mutations: Option<Arc<Mutex<usize>>>,
}

#[async_trait]
impl FlexEventSource for UnavailableOctopusSource {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities { has_tariffs: self.was_octopus, ..Default::default() }
    }

    fn integration_health(&self) -> crate::ports::OctopusHealth {
        self.health.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
    fn next_poll_at(&self, stamp: i64) {
        self.health.lock().unwrap_or_else(|p| p.into_inner()).next_poll_ms = Some(stamp);
    }
    async fn events(&self) -> Result<Vec<FlexEvent>, String> {
        let mut health = self.health.lock().unwrap_or_else(|p| p.into_inner());
        let now = now_ms() as i64;
        health.last_poll_ms = Some(now); health.last_error_ms = Some(now);
        health.last_error = Some(if self.error.contains("API-key") { "auth" } else { "unknown" }.into());
        health.consecutive_failures = health.consecutive_failures.saturating_add(1);
        Err(self.error.clone())
    }

    async fn join(&self, _: &str) -> Result<(), FlexMutationError> {
        #[cfg(test)]
        if let Some(mutations) = &self.mutations {
            *mutations.lock().unwrap() += 1;
        }
        Err(FlexMutationError { error_code: None, message: self.error.clone() })
    }

    async fn book(&self, _: &str) -> Result<(), FlexMutationError> {
        #[cfg(test)]
        if let Some(mutations) = &self.mutations {
            *mutations.lock().unwrap() += 1;
        }
        Err(FlexMutationError { error_code: None, message: self.error.clone() })
    }
}

fn spawn_octopus_poll(
    unit: &OctopusUnit,
    client: Arc<dyn FlexEventSource>,
    state: Arc<OctopusStateStore>,
    cache: OctopusEventCache,
    history: Option<Arc<dyn HistoryStore>>,
    notifications: NotificationDispatcher,
) -> JoinHandle<()> {
    if unit.provider_kind == "octopus" {
        let advisories = crate::domain::policy_warnings(&unit.policy);
        for warning in advisories.warnings {
            tracing::warn!(site = %unit.site, "Octopus policy warning: {warning}");
        }
        for notice in advisories.notices {
            tracing::info!(site = %unit.site, "Octopus policy notice: {notice}");
        }
    }
    if unit.control.is_none() {
        tracing::info!(site = %unit.site, provider = %unit.provider_kind,
            "scheduler automation unavailable: site has no controllable inverter");
    }
    let site = unit.site.clone();
    let policy = unit.policy.clone();
    let control = unit.control.clone();
    let base_poll = unit.poll;
    let tick_context = OctopusTickContext::default();
    #[cfg(test)]
    let startup_result = unit.startup_result.clone();
    tokio::spawn(async move {
        tracing::info!(site, "hardware write guard active");
        let mut backoff = None;
        let mut consecutive_failures = 0_u64;
        let mut failing_since = None;
        let mut last_failure_warning = None;
        // A FoxESS group repeats every day. Purge any receipt whose event has
        // already ended before the first Octopus fetch, so a service outage
        // across a window end cannot leave paid grid charging scheduled.
        let startup_now = now_ms() as i64;
        let startup_failures = purge_expired_receipts_at_startup(
            &site,
            &policy,
            control.as_deref(),
            &state,
            history.as_deref(),
            &notifications,
            startup_now,
        )
        .await;
        #[cfg(test)]
        if let Some(startup_result) = startup_result {
            *startup_result
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(startup_failures);
            return;
        }
        if !startup_failures.is_empty() {
            tracing::warn!(
                site,
                error = %startup_failures.join("; "),
                "startup scheduler cleanup needs retry"
            );
        }
        loop {
            let now = now_ms() as i64;
            let outcome = octopus_tick(
                &site,
                &policy,
                client.as_ref(),
                control.as_deref(),
                &state,
                &cache,
                history.as_deref(),
                &notifications,
                now,
                &tick_context,
            )
            .await;
            let failures = outcome.failures;

            if outcome.fetch_succeeded {
                let standing_refusals = state
                    .site(&site)
                    .into_iter()
                    .filter_map(|(event_code, event)| {
                        event.refusal.map(|refusal| {
                            format!(
                                "{event_code} {} {}: {}",
                                refusal.operation, refusal.code, refusal.message
                            )
                        })
                    })
                    .collect::<Vec<_>>();
                if !standing_refusals.is_empty() {
                    tracing::info!(
                        site,
                        refusals = %standing_refusals.join("; "),
                        "Octopus poll completed with standing refusal"
                    );
                }
            }

            let succeeded = octopus_tick_succeeded(outcome.fetch_succeeded, &failures);
            let (delay, next_backoff) = next_poll_delay(base_poll, backoff, succeeded);
            if succeeded {
                consecutive_failures = 0;
                failing_since = None;
                last_failure_warning = None;
            } else {
                let now = Instant::now();
                consecutive_failures = consecutive_failures.saturating_add(1);
                let failing_since_at = *failing_since.get_or_insert(now);
                let failing_for = now.saturating_duration_since(failing_since_at);
                let since_last_warning = last_failure_warning
                    .map(|last_warning| now.saturating_duration_since(last_warning));
                if should_warn_for_poll_failure(
                    consecutive_failures,
                    failing_for,
                    since_last_warning,
                    next_backoff != backoff,
                ) {
                    tracing::warn!(
                        site,
                        consecutive_failures,
                        failing_for = ?failing_for,
                        error = %failures.join("; "),
                        "Octopus poll failed; next retry in {delay:?}"
                    );
                    last_failure_warning = Some(now);
                }
            }
            backoff = next_backoff;
            client.next_poll_at((now_ms() as i64).saturating_add(delay.as_millis().min(i64::MAX as u128) as i64));
            tokio::time::sleep(delay).await;
        }
    })
}

/// Run one complete Octopus control iteration at the supplied time. This is
/// shared by the real poll task and the in-crate simulator.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn octopus_tick(
    site: &str,
    policy: &FlexPolicy,
    source: &dyn FlexEventSource,
    control: Option<&dyn SchedulerControl>,
    state: &OctopusStateStore,
    cache: &OctopusEventCache,
    history: Option<&dyn HistoryStore>,
    notifications: &NotificationDispatcher,
    now_ms: i64,
    context: &OctopusTickContext,
) -> OctopusTickOutcome {
    let fetched = source.events().await;
    let fetch_succeeded = fetched.is_ok();
    let mut observation_failures = Vec::new();
    if let Ok(events) = &fetched {
        if let Err(error) = record_happy_hour_cancellations(state, site, events) {
            observation_failures.push(format!("persist Happy Hour cancellations: {error}"));
        }
        for event in events {
            // The complete listing includes finished bookings. Persist those
            // too, before a future listing can omit them.
            let mut observed = event.clone();
            observed.refresh_confirmation();
            if let Err(error) = record_happy_hour_booking(state, site, &observed) {
                observation_failures.push(format!("{}: persist Happy Hour evidence: {error}", event.code));
            }
        }
    }
    let prior = state.site(site);
    let mut plan = decide_octopus_tick_with_context(
        fetched.as_deref().unwrap_or_default(),
        policy,
        now_ms,
        &prior,
        context,
        source.capabilities(),
    );
    if !observation_failures.is_empty() {
        // Never spend more tokens when booking evidence cannot be persisted.
        for decision in &mut plan.events {
            decision.commitment = None;
            decision.schedule = false;
        }
    }
    match &fetched {
        Ok(_) => {
            let visible = plan
                .events
                .iter()
                .map(|decision| decision.event.clone())
                .collect();
            cache
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(site.to_owned(), Ok(visible));
        }
        Err(error) => {
            cache
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(site.to_owned(), Err(error.clone()));
        }
    }
    let mut failures = run_octopus_actions(
        site,
        policy,
        control,
        source,
        state,
        history,
        notifications,
        now_ms,
        context,
        &mut plan,
    )
    .await;
    failures.extend(observation_failures);

    // One additional read-only scheduler request per poll. An
    // unavailable observation is report-only and cannot turn a successful
    // Octopus fetch into a failed tick or cause a restorative write.
    observe_third_party_scheduler_wipe(site, control, state, history, notifications, now_ms).await;

    match fetched {
        Ok(_) => {
            // A successful join changes the public joined flag after the
            // initial observe/report snapshot above.
            let visible = plan
                .events
                .iter()
                .map(|decision| decision.event.clone())
                .collect();
            cache
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(site.to_owned(), Ok(visible));
        }
        Err(error) => failures.insert(0, error),
    }

    OctopusTickOutcome {
        failures,
        fetch_succeeded,
    }
}

async fn observe_third_party_scheduler_wipe(
    site: &str,
    control: Option<&dyn SchedulerControl>,
    state: &OctopusStateStore,
    history: Option<&dyn HistoryStore>,
    notifications: &NotificationDispatcher,
    now_ms: i64,
) {
    let Some(control) = control else { return };
    let groups = match control.read_scheduler_groups().await {
        Ok(groups) => groups,
        Err(error) => {
            tracing::info!(site, error = %error, "scheduler wipe observation unavailable");
            return;
        }
    };
    let receipts = state
        .site(site)
        .into_values()
        .filter_map(|event| event.receipt)
        .collect::<Vec<_>>();
    let foreign = groups
        .into_iter()
        .filter(|group| !receipts.iter().any(|receipt| control.receipt_matches(receipt, group)))
        .collect::<Vec<_>>();
    let mut newly_missing = Vec::new();
    let update = state.update_scheduler_observation(site, |observation| {
        for prior in &observation.previous_foreign_groups {
            if !foreign.contains(prior) && !observation.missing_foreign_groups.contains(prior) {
                newly_missing.push(prior.clone());
            }
        }
        // Reappearance clears the current warning. A later disappearance is
        // another state edge, not a per-poll warning storm.
        observation
            .missing_foreign_groups
            .retain(|group| !foreign.contains(group));
        observation
            .missing_foreign_groups
            .extend(newly_missing.iter().cloned());
        observation.previous_foreign_groups = foreign;
    });
    if let Err(error) = update {
        tracing::warn!(site, error = %error, "could not persist scheduler wipe observation");
        return;
    }
    for group in newly_missing {
        let label = scheduler_group_label(&group);
        tracing::warn!(site, group = %label, "third-party scheduler group disappeared between polls; not restoring it");
        if let Some(history) = history {
            let code = AlertCode::ThirdPartySchedulerGroupDisappeared;
            history.record_alert(AlertRecord {
                site: site.to_owned(),
                device: control.device_sn().to_owned(),
                code: code.code().to_owned(),
                severity: code.severity().code().to_owned(),
                message: format!("{}: {label}; no restore was attempted", code.message()),
                active: true,
                ts_ms: now_ms,
            });
        }
        notify_control_outcome(
            notifications,
            site,
            "scheduler",
            "third_party_scheduler_group_disappeared",
            &format!("third-party scheduler group disappeared: {label}"),
            now_ms,
        );
    }
}

/// Performs the receipt-bound cleanup that must happen before the first event
/// fetch. This is deliberately separate from the polling loop so startup can
/// be exercised without an Octopus request.
pub(crate) async fn purge_expired_receipts_at_startup(
    site: &str,
    policy: &FlexPolicy,
    control: Option<&dyn SchedulerControl>,
    state: &OctopusStateStore,
    history: Option<&dyn HistoryStore>,
    notifications: &NotificationDispatcher,
    now_ms: i64,
) -> Vec<String> {
    let cleanups = state.site(site).iter()
        .filter_map(|(code, event)| cleanup_decision(code, event, now_ms))
        .collect::<Vec<_>>();
    run_scheduler_cleanups(
        site,
        policy,
        control,
        state,
        history,
        notifications,
        now_ms,
        &cleanups,
    )
    .await
}

/// Persist a refusal before returning to the poll loop, so a service restart
/// cannot turn a standing account refusal back into a 15-minute mutation storm.
#[allow(clippy::too_many_arguments)]
fn record_octopus_refusal(
    state: &OctopusStateStore,
    site: &str,
    event_code: &str,
    end_ms: i64,
    cleanup_deadline_ms: i64,
    operation: &str,
    code: &str,
    message: &str,
    now_ms: i64,
) -> anyhow::Result<bool> {
    let mut changed = false;
    state.update_site(site, |events| {
        let event = events.entry(event_code.to_owned()).or_default();
        event.end_ms = end_ms;
        event.cleanup_deadline_ms = cleanup_deadline_ms;
        match event.refusal.as_mut() {
            Some(refusal) if refusal.operation == operation => {
                changed = refusal.code != code || refusal.message != message;
                refusal.code = code.to_owned();
                refusal.message = message.to_owned();
                refusal.last_ms = now_ms;
                refusal.attempts = refusal.attempts.saturating_add(1);
            }
            _ => {
                changed = true;
                event.refusal = Some(OctopusRefusal {
                    operation: operation.to_owned(),
                    code: code.to_owned(),
                    message: message.to_owned(),
                    first_ms: now_ms,
                    last_ms: now_ms,
                    attempts: 1,
                });
            }
        }
    })?;
    Ok(changed)
}

/// Persist a scheduler write failure before returning to the poll loop. The
/// boolean is an edge detector for WARN logging: repeated identical failures
/// remain visible in standing state without becoming a warning storm.
#[allow(clippy::too_many_arguments)]
fn record_octopus_write_failure(
    state: &OctopusStateStore,
    site: &str,
    event_code: &str,
    end_ms: i64,
    cleanup_deadline_ms: i64,
    joined: bool,
    message: &str,
    now_ms: i64,
) -> anyhow::Result<bool> {
    let mut changed = false;
    state.update_site(site, |events| {
        let event = events.entry(event_code.to_owned()).or_default();
        event.end_ms = end_ms;
        event.cleanup_deadline_ms = cleanup_deadline_ms;
        event.joined |= joined;
        event.cleanup_terminal = false;
        match event.write_failure.as_mut() {
            Some(failure) => {
                changed = failure.message != message;
                failure.message = message.to_owned();
                failure.last_ms = now_ms;
                failure.attempts = failure.attempts.saturating_add(1);
            }
            None => {
                changed = true;
                event.write_failure = Some(OctopusWriteFailure {
                    message: message.to_owned(),
                    first_ms: now_ms,
                    last_ms: now_ms,
                    attempts: 1,
                });
            }
        }
    })?;
    Ok(changed)
}

fn mark_octopus_event_joined(
    events: &mut SiteOctopusState,
    event_code: String,
    end_ms: i64,
    cleanup_deadline_ms: i64,
) {
    events
        .entry(event_code)
        .and_modify(|prior| {
            prior.end_ms = end_ms;
            prior.cleanup_deadline_ms = cleanup_deadline_ms;
            prior.joined = true;
            prior.refusal = None;
        })
        .or_insert(DurableOctopusEvent {
            end_ms,
            cleanup_deadline_ms,
            joined: true,
            ..DurableOctopusEvent::default()
        });
}

/// Announce only the first observed transition to an externally joined event.
/// The durable state makes this edge-triggered across polls and restarts.
fn should_announce_already_joined(
    event_is_joined: bool,
    prior: Option<&DurableOctopusEvent>,
) -> bool {
    event_is_joined && prior.is_none_or(|prior| !prior.joined)
}

/// An explicit unjoined event withdraws a previously confirmed booking, or
/// invalidates a legacy live charge receipt. Missing events and failed fetches
/// are not cancellation evidence, nor is a new booking awaiting confirmation.
fn record_happy_hour_cancellations(
    state: &OctopusStateStore,
    site: &str,
    fetched: &[FlexEvent],
) -> anyhow::Result<()> {
    let prior = state.site(site);
    let cancelled = fetched.iter().filter(|event| {
        event.kind.participation() == FlexParticipation::CapacityBooking && !event.joined
            && prior.get(&event.code).is_some_and(|state| {
                let booking = state.happy_hour.as_ref();
                !booking.is_some_and(|booking| booking.cancelled)
                    && (booking.is_some_and(|booking| booking.confirmed_logged)
                        || (state.receipt.is_some() && !state.decided_dry_run))
            })
    }).map(|event| event.code.clone()).collect::<Vec<_>>();
    if cancelled.is_empty() { return Ok(()); }
    state.update_site(site, |events| {
        for code in &cancelled {
            if let Some(durable) = events.get_mut(code) {
                let start_ms = fetched.iter().find(|event| &event.code == code).unwrap().start_ms;
                let booking = durable.happy_hour.get_or_insert_with(|| HappyHourBookingState {
                    start_ms, ..HappyHourBookingState::default()
                });
                booking.cancelled = true;
            }
        }
    })?;
    for code in cancelled {
        tracing::info!(site, event_code = %code,
            "Octopus booking confirmation withdrawn; cancelling automation charge group");
    }
    Ok(())
}

/// Booking history and log edges are durable; confirmation itself remains a
/// property of this tick's raw fetch and is never reconstructed from history.
fn record_happy_hour_booking(
    state: &OctopusStateStore,
    site: &str,
    event: &FlexEvent,
) -> anyhow::Result<()> {
    if event.kind.participation() != FlexParticipation::CapacityBooking || !event.joined {
        return Ok(());
    }
    let prior = state.site(site).get(&event.code).cloned().unwrap_or_default();
    let mut booking = prior.happy_hour.clone().unwrap_or_default();
    booking.start_ms = event.start_ms;
    let withheld = !event.octopus_confirmed && !booking.withheld_logged;
    let confirmed = event.octopus_confirmed && !booking.confirmed_logged;
    booking.withheld_logged |= withheld;
    booking.confirmed_logged |= confirmed;
    if !prior.joined || prior.happy_hour.as_ref() != Some(&booking)
        || (event.octopus_confirmed && prior.refusal.is_some())
    {
        state.update_site(site, |events| {
            let durable = events.entry(event.code.clone()).or_default();
            durable.end_ms = event.end_ms;
            durable.joined = true;
            durable.happy_hour = Some(booking);
            if event.octopus_confirmed {
                durable.refusal = None;
            }
        })?;
    }
    if withheld {
        tracing::info!(site, event_code = %event.code,
            "Happy Hour locally booked; scheduling withheld pending Octopus confirmation");
    }
    if confirmed {
        tracing::info!(site, event_code = %event.code,
            "Happy Hour booking confirmed by Octopus event listing");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_octopus_actions(
    site: &str,
    policy: &FlexPolicy,
    control: Option<&dyn SchedulerControl>,
    client: &dyn FlexEventSource,
    state: &OctopusStateStore,
    history: Option<&dyn HistoryStore>,
    notifications: &NotificationDispatcher,
    now_ms: i64,
    context: &OctopusTickContext,
    plan: &mut OctopusTickPlan,
) -> Vec<String> {
    let mut failures = Vec::new();
    for decision in &mut plan.events {
        let event_code = decision.event.state_key().into_owned();
        let end_ms = decision.event.end_ms;
        // This is intentionally recorded even for read-only/no-action plans:
        // the promotion gate compares what each instance *decided*, not just
        // the subset of decisions that happened to reach a writer.
        record_flex_audit(
            history,
            site,
            &event_code,
            "decision",
            if decision.schedule { "schedule" } else { "observe" },
            policy.dry_run,
            &serde_json::to_string(&decision.intent).unwrap_or_else(|_| "intent_encode_failed".into()),
            now_ms,
        );
        notify_pending_event(
            notifications,
            site,
            policy,
            &decision.event,
            state.site(site).get(&event_code),
            now_ms,
        );
        let cleanup_deadline_ms =
            same_day_cleanup_deadline_for_event(end_ms, &policy.timezone).unwrap_or_default();
        let prior = state.site(site).get(&event_code).cloned();
        if should_announce_already_joined(decision.event.joined, prior.as_ref()) {
            if let Err(error) = state.update_site(site, |events| {
                mark_octopus_event_joined(events, event_code.clone(), end_ms, cleanup_deadline_ms);
            }) {
                failures.push(format!("{event_code}: persist joined state: {error}"));
                continue;
            }
            tracing::info!(
                site,
                event_code,
                operation = "none",
                event_kind = ?decision.event.kind,
                event_start_ms = decision.event.start_ms,
                dry_run = false,
                "Octopus event was already joined when first seen; no mutation sent"
            );
        }

        if let Some(commitment) = decision.commitment {
            let (action, success, detail, result) = match commitment {
                EventCommitment::Join => (
                    "join",
                    "joined",
                    "auto_join policy accepted the event",
                    client.join(&decision.event.code).await,
                ),
                EventCommitment::Book => (
                    "book",
                    "booked",
                    "auto_join policy accepted the Weekend Happy Hour",
                    client.book(&decision.event.code).await,
                ),
            };
            match result {
                Ok(()) => {
                    record_flex_audit(
                        history,
                        site,
                        &event_code,
                        action,
                        success,
                        false,
                        detail,
                        now_ms,
                    );
                    tracing::info!(
                        site,
                        event_code,
                        operation = action,
                        event_kind = ?decision.event.kind,
                        event_start_ms = decision.event.start_ms,
                        dry_run = false,
                        "Octopus accepted mutation sent by automation"
                    );
                    if let Err(error) = state.update_site(site, |events| {
                        mark_octopus_event_joined(
                            events,
                            event_code.clone(),
                            end_ms,
                            cleanup_deadline_ms,
                        );
                    }) {
                        failures.push(format!("{event_code}: persist {action} receipt: {error}"));
                        continue;
                    }
                    decision.event.joined = true;
                }
                Err(error) if is_octopus_refusal(&error) => {
                    let code = error.error_code.as_deref().expect("checked above");
                    let changed = match record_octopus_refusal(
                        state,
                        site,
                        &event_code,
                        end_ms,
                        cleanup_deadline_ms,
                        action,
                        code,
                        &error.message,
                        now_ms,
                    ) {
                        Ok(changed) => changed,
                        Err(persist_error) => {
                            failures.push(format!(
                                "{event_code}: persist {action} refusal: {persist_error}"
                            ));
                            continue;
                        }
                    };
                    record_flex_audit(
                        history,
                        site,
                        &event_code,
                        action,
                        "refused",
                        false,
                        &error.message,
                        now_ms,
                    );
                    if changed {
                        tracing::warn!(
                            site,
                            event_code,
                            operation = action,
                            error_code = code,
                            message = %error.message,
                            "Octopus declined event mutation"
                        );
                    }
                    notify_control_outcome(
                        notifications,
                        site,
                        &event_code,
                        "octopus_refused",
                        &error.message,
                        now_ms,
                    );
                    continue;
                }
                Err(error) => {
                    record_flex_audit(
                        history,
                        site,
                        &event_code,
                        action,
                        "failed",
                        false,
                        &error.message,
                        now_ms,
                    );
                    failures.push(format!("{event_code}: {action}: {error}"));
                    notify_control_outcome(
                        notifications,
                        site,
                        &event_code,
                        "octopus_failed",
                        &error.message,
                        now_ms,
                    );
                    continue;
                }
            }
        }

        if let Err(error) = record_happy_hour_booking(state, site, &decision.event) {
            failures.push(format!("{event_code}: persist Happy Hour evidence: {error}"));
            continue;
        }

        let Err(error) = &decision.intent else {
            if decision.schedule {
                if state.money_breaker(site).tripped {
                    // A durable breaker trip is stronger than configuration:
                    // stay in guarded-observe until the owner explicitly
                    // resets it. Do not turn a retry or restart into a new
                    // same-day scheduler write.
                    record_flex_audit(
                        history,
                        site,
                        &event_code,
                        "breaker_guarded_observe",
                        "refused",
                        false,
                        "money breaker is tripped; automation writes are guarded-observe",
                        now_ms,
                    );
                    continue;
                }
                let ScheduleIntent::Group(group) = decision.intent.as_ref().expect("checked above")
                else {
                    continue;
                };
                let Some(control) = control else {
                    let reason = "no controllable inverter is configured for schedule apply";
                    tracing::info!(site, event_code, reason, "scheduler write skipped");
                    record_flex_audit(history, site, &event_code, "schedule_write", "skipped",
                        policy.dry_run, reason, now_ms);
                    continue;
                };
                let cleanup_deadline_ms =
                    match same_day_cleanup_deadline_for_event(end_ms, &policy.timezone) {
                        Ok(deadline) => deadline,
                        Err(error) => {
                            failures
                                .push(format!("{event_code}: scheduler cleanup deadline: {error}"));
                            continue;
                        }
                    };
                let joined = decision.event.joined;
                let happy_hour = state.site(site).get(&event_code).and_then(|event| event.happy_hour.clone());
                if context.hardware_guard_enabled() {
                    if let Err(reason) =
                        guard_automation_write(group, &decision.event, joined, policy, now_ms)
                    {
                        record_flex_audit(
                            history,
                            site,
                            &event_code,
                            "guard_refused",
                            "refused",
                            false,
                            &reason,
                            now_ms,
                        );
                        notify_control_outcome(
                            notifications,
                            site,
                            &event_code,
                            "guard_refused",
                            &reason,
                            now_ms,
                        );
                        continue;
                    }
                }
                let provisional_code = event_code.clone();
                let ledger_code = event_code.clone();
                let ledger_event = decision.event.clone();
                let persist_before_write = |receipt: &SchedulerReceipt| {
                    state.update_site(site, |events| {
                        // A retry persists a fresh crash-safe receipt before
                        // touching FoxESS.  Preserve its durable failure
                        // ladder; replacing the whole record with `None`
                        // here would turn every 15-minute poll back into a
                        // first attempt.
                        let write_failure = events
                            .get(&provisional_code)
                            .and_then(|event| event.write_failure.clone());
                        events.insert(
                            provisional_code.clone(),
                            DurableOctopusEvent {
                                end_ms,
                                cleanup_deadline_ms,
                                joined,
                                schedule_decided: true,
                                decided_dry_run: false,
                                cleanup_terminal: false,
                                receipt: Some(receipt.clone()),
                                refusal: None,
                                write_failure,
                                happy_hour: happy_hour.clone(),
                            },
                        );
                    })?;
                    // The watchdog needs durable ownership evidence before a
                    // successful FoxESS response is observed. Otherwise a
                    // crash (or a deliberately bypassed guard) leaves the
                    // just-written dateless group unbounded until the next
                    // planner pass.
                    append_automation_ledger(
                        state,
                        site,
                        &ledger_code,
                        &ledger_event,
                        policy,
                        receipt.clone(),
                    )
                };
                let result = if policy.dry_run {
                    Ok(SchedulerApplyResult::DryRun)
                } else {
                    control.append_schedule_group_durable(group, false, &persist_before_write).await
                };
                match result {
                    Ok(SchedulerApplyResult::DryRun) => {
                        let persist = state.update_site(site, |events| {
                            events.insert(
                                event_code.clone(),
                                DurableOctopusEvent {
                                    end_ms,
                                    cleanup_deadline_ms,
                                    joined,
                                    schedule_decided: true,
                                    decided_dry_run: true,
                                    cleanup_terminal: false,
                                    receipt: None,
                                    refusal: None,
                                    write_failure: None,
                                    happy_hour: happy_hour.clone(),
                                },
                            );
                        });
                        record_flex_audit(
                            history,
                            site,
                            &event_code,
                            "schedule_write",
                            "dry_run",
                            true,
                            &serde_json::to_string(group).unwrap_or_else(|_| "{}".into()),
                            now_ms,
                        );
                        if let Err(error) = persist {
                            failures
                                .push(format!("{event_code}: persist dry-run decision: {error}"));
                        }
                        notify_control_outcome(
                            notifications,
                            site,
                            &event_code,
                            "schedule_write",
                            "dry-run write",
                            now_ms,
                        );
                    }
                    Ok(SchedulerApplyResult::Applied(receipt)) => {
                        let persist = state.update_site(site, |events| {
                            events.insert(
                                event_code.clone(),
                                DurableOctopusEvent {
                                    end_ms,
                                    cleanup_deadline_ms,
                                    joined,
                                    schedule_decided: true,
                                    decided_dry_run: false,
                                    cleanup_terminal: false,
                                    receipt: Some(receipt),
                                    refusal: None,
                                    write_failure: None,
                                    happy_hour: happy_hour.clone(),
                                },
                            );
                        });
                        record_flex_audit(
                            history,
                            site,
                            &event_code,
                            "schedule_write",
                            if persist.is_ok() {
                                "applied"
                            } else {
                                "applied_provisional_receipt_only"
                            },
                            false,
                            &serde_json::to_string(group).unwrap_or_else(|_| "{}".into()),
                            now_ms,
                        );
                        if let Err(error) = persist {
                            failures.push(format!(
                                "{event_code}: persist verified scheduler receipt: {error}"
                            ));
                        }
                        notify_control_outcome(
                            notifications,
                            site,
                            &event_code,
                            "schedule_write",
                            "automation scheduler write applied",
                            now_ms,
                        );
                    }
                    Ok(SchedulerApplyResult::AlreadyPresent(receipt)) => {
                        let persist = state.update_site(site, |events| {
                            events.insert(
                                event_code.clone(),
                                DurableOctopusEvent {
                                    end_ms,
                                    cleanup_deadline_ms,
                                    joined,
                                    schedule_decided: true,
                                    decided_dry_run: false,
                                    cleanup_terminal: false,
                                    receipt: Some(receipt),
                                    refusal: None,
                                    write_failure: None,
                                    happy_hour: happy_hour.clone(),
                                },
                            );
                        });
                        record_flex_audit(
                            history,
                            site,
                            &event_code,
                            "schedule_write",
                            "already_present",
                            false,
                            &serde_json::to_string(group).unwrap_or_else(|_| "{}".into()),
                            now_ms,
                        );
                        tracing::warn!(site, event_code, "adopted existing identical group");
                        if let Err(error) = persist {
                            failures.push(format!(
                                "{event_code}: persist adopted scheduler receipt: {error}"
                            ));
                        }
                        notify_control_outcome(
                            notifications,
                            site,
                            &event_code,
                            "schedule_write",
                            "automation scheduler write adopted an existing group",
                            now_ms,
                        );
                    }
                    Ok(SchedulerApplyResult::Conflict { message }) => {
                        let changed = match record_octopus_write_failure(
                            state,
                            site,
                            &event_code,
                            end_ms,
                            cleanup_deadline_ms,
                            joined,
                            &message,
                            now_ms,
                        ) {
                            Ok(changed) => changed,
                            Err(persist_error) => {
                                failures.push(format!(
                                    "{event_code}: persist schedule conflict: {persist_error}"
                                ));
                                continue;
                            }
                        };
                        record_flex_audit(
                            history,
                            site,
                            &event_code,
                            "schedule_write",
                            "conflict",
                            false,
                            &message,
                            now_ms,
                        );
                        if changed {
                            tracing::warn!(site, event_code, message = %message, "FoxESS scheduler write conflicts with an existing group");
                        } else {
                            tracing::info!(
                                site,
                                event_code,
                                "FoxESS scheduler write conflict remains in standing state"
                            );
                        }
                        notify_control_outcome(
                            notifications,
                            site,
                            &event_code,
                            "schedule_write_conflict",
                            &message,
                            now_ms,
                        );
                    }
                    Err(error) => {
                        let message = error.to_string();
                        let changed = match record_octopus_write_failure(
                            state,
                            site,
                            &event_code,
                            end_ms,
                            cleanup_deadline_ms,
                            joined,
                            &message,
                            now_ms,
                        ) {
                            Ok(changed) => changed,
                            Err(persist_error) => {
                                failures.push(format!(
                                    "{event_code}: persist schedule failure: {persist_error}"
                                ));
                                continue;
                            }
                        };
                        record_flex_audit(
                            history,
                            site,
                            &event_code,
                            "schedule_write",
                            "failed",
                            policy.dry_run,
                            &message,
                            now_ms,
                        );
                        if changed {
                            tracing::warn!(site, event_code, error = %message, "FoxESS scheduler write failed");
                        } else {
                            tracing::info!(
                                site,
                                event_code,
                                "FoxESS scheduler write failure remains in standing state"
                            );
                        }
                        notify_control_outcome(
                            notifications,
                            site,
                            &event_code,
                            "schedule_write_failed",
                            &message,
                            now_ms,
                        );
                    }
                }
            }
            continue;
        };
        failures.push(format!("{event_code}: schedule intent: {error}"));
    }

    failures.extend(
        run_scheduler_cleanups(
            site,
            policy,
            control,
            state,
            history,
            notifications,
            now_ms,
            &plan.cleanup,
        )
        .await,
    );
    failures
}

#[allow(clippy::too_many_arguments)]
async fn run_scheduler_cleanups(
    site: &str,
    policy: &FlexPolicy,
    control: Option<&dyn SchedulerControl>,
    state: &OctopusStateStore,
    history: Option<&dyn HistoryStore>,
    notifications: &NotificationDispatcher,
    now_ms: i64,
    cleanups: &[CleanupDecision],
) -> Vec<String> {
    let mut failures = Vec::new();
    for cleanup in cleanups {
        let Some(receipt) = cleanup.receipt.as_ref() else {
            continue;
        };
        let Some(control) = control else {
            let error = format!(
                "{}: no controllable inverter is configured for schedule cleanup",
                cleanup.event_code
            );
            record_expired_scheduler_alert(history, site, "scheduler", cleanup, true, now_ms);
            failures.push(error);
            continue;
        };
        let result = if !control.owns_receipt(receipt) {
            Err(anyhow::anyhow!("scheduler receipt belongs to a different inverter"))
        } else if policy.dry_run {
            Ok(SchedulerCleanupResult::DryRun)
        } else {
            control.cleanup_schedule_group(receipt, false).await
        };
        match result {
            Ok(result) => {
                let outcome = match result {
                    SchedulerCleanupResult::DryRun => "dry_run",
                    SchedulerCleanupResult::Removed => "removed",
                    SchedulerCleanupResult::AlreadyAbsent => "already_absent",
                    SchedulerCleanupResult::SkippedOwnerEdited => "skipped_owner_edited",
                    SchedulerCleanupResult::Ambiguous => "ambiguous",
                };
                record_flex_audit(
                    history,
                    site,
                    &cleanup.event_code,
                    "schedule_cleanup",
                    outcome,
                    result == SchedulerCleanupResult::DryRun,
                    if cleanup.booking_cancelled {
                        "receipt-bound cleanup after Octopus booking cancellation"
                    } else if cleanup.past_deadline {
                        "receipt-bound cleanup past same-day deadline"
                    } else {
                        "receipt-bound cleanup after event end"
                    },
                    now_ms,
                );
                match result {
                    SchedulerCleanupResult::Removed | SchedulerCleanupResult::AlreadyAbsent => {
                        record_expired_scheduler_alert(
                            history,
                            site,
                            control.device_sn(),
                            cleanup,
                            false,
                            now_ms,
                        )
                    }
                    SchedulerCleanupResult::DryRun => record_expired_scheduler_alert(
                        history,
                        site,
                        control.device_sn(),
                        cleanup,
                        true,
                        now_ms,
                    ),
                    SchedulerCleanupResult::SkippedOwnerEdited => {
                        record_owner_edited_scheduler_alert(
                            history,
                            site,
                            control.device_sn(),
                            cleanup,
                            now_ms,
                        );
                    }
                    SchedulerCleanupResult::Ambiguous => {
                        tracing::warn!(site, event_code = %cleanup.event_code, "scheduler cleanup ownership is ambiguous; retaining durable receipt");
                    }
                }
                notify_control_outcome(
                    notifications,
                    site,
                    &cleanup.event_code,
                    "schedule_cleanup",
                    outcome,
                    now_ms,
                );
                if cleanup.booking_cancelled {
                    tracing::info!(site, event_code = %cleanup.event_code, outcome,
                        "Cancelled Happy Hour automation charge cleanup completed");
                }
                if matches!(
                    result,
                    SchedulerCleanupResult::Removed
                        | SchedulerCleanupResult::AlreadyAbsent
                        | SchedulerCleanupResult::SkippedOwnerEdited
                ) {
                    if let Err(error) = state.update_site(site, |events| {
                        if let Some(event) = events.get_mut(&cleanup.event_code) {
                            // Keep this terminal hand-off through the event end.
                            // Without it a still-upcoming event can be re-decided
                            // and re-written after an owner edit.
                            event.cleanup_terminal = true;
                            event.schedule_decided = true;
                            event.receipt = None;
                            event.write_failure = None;
                        }
                    }) {
                        failures.push(format!(
                            "{}: persist terminal cleanup state: {error}",
                            cleanup.event_code
                        ));
                    }
                }
            }
            Err(error) => {
                record_flex_audit(
                    history,
                    site,
                    &cleanup.event_code,
                    "schedule_cleanup",
                    "failed",
                    policy.dry_run,
                    &error.to_string(),
                    now_ms,
                );
                record_expired_scheduler_alert(
                    history,
                    site,
                    control.device_sn(),
                    cleanup,
                    true,
                    now_ms,
                );
                failures.push(format!("{}: schedule cleanup: {error}", cleanup.event_code));
                notify_control_outcome(
                    notifications,
                    site,
                    &cleanup.event_code,
                    "schedule_cleanup_failed",
                    &error.to_string(),
                    now_ms,
                );
            }
        }
    }
    // Keep joined Happy Hour history through its ISO week so cleanup cannot
    // free a booking allowance. Other terminal fences expire strictly at end.
    if let Err(error) = state.update_site(site, |events| {
        events.retain(|_, event| {
            let retain_booking = event.joined && event.happy_hour.as_ref().is_some_and(|booking| {
                match (happy_hour_week(booking.start_ms, &policy.timezone), happy_hour_week(now_ms, &policy.timezone)) {
                    (Some(event_week), Some(now_week)) => event_week >= now_week,
                    _ => true,
                }
            });
            retain_booking || !(event.cleanup_terminal && now_ms > event.end_ms)
        });
    }) {
        failures.push(format!("purge terminal cleanup state: {error}"));
    }
    failures
}

fn notify_control_outcome(
    notifications: &NotificationDispatcher,
    site: &str,
    event_code: &str,
    condition: &str,
    message: &str,
    now_ms: i64,
) {
    notifications.notify(
        condition,
        OwnerNotification {
            title: format!("Solar automation: {condition}"),
            message: message.to_owned(),
            severity: "warning".into(),
            site: site.to_owned(),
            event_code: event_code.to_owned(),
            ts: now_ms,
        },
    );
}

/// Visible liveness warnings are emitted from the production tick, not from
/// the planner: a future planner change cannot silence an already-booked hour.
fn notify_pending_event(
    notifications: &NotificationDispatcher,
    site: &str,
    policy: &FlexPolicy,
    event: &FlexEvent,
    state: Option<&DurableOctopusEvent>,
    now_ms: i64,
) {
    if !event.joined {
        return;
    }
    if policy.dry_run && event.end_ms > now_ms {
        notify_control_outcome(
            notifications,
            site,
            &event.code,
            "writes_disabled_pending",
            "writes are disabled while a booked event is pending",
            now_ms,
        );
    }
    let scheduled = state.is_some_and(|state| state.receipt.is_some());
    let until_start = event.start_ms.saturating_sub(now_ms);
    for (minutes, condition) in [
        (60_i64, "event_starts_60m_unscheduled"),
        (15_i64, "event_starts_15m_unscheduled"),
    ] {
        // The scheduler tick is phase-offset from wall-clock quarter-hours.
        // Warn before the calendar 60/15-minute marks rather than discovering
        // the absence after them; duplicate suppression keeps this one alert.
        if !scheduled && until_start > 0 && until_start <= (minutes + 75) * 60_000 {
            notify_control_outcome(
                notifications,
                site,
                &event.code,
                condition,
                &format!("booked event starts in {minutes} min and no group is scheduled"),
                now_ms,
            );
        }
    }
}

fn meter_value(telemetry: &Telemetry, name: &str) -> Option<f64> {
    telemetry
        .extra
        .get(name)
        .copied()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn scheduler_group_active(period: &crate::ports::ObservedSchedulePeriod, now_ms: i64, timezone: &str) -> bool {
    let Some((timezone, now)) = Tz::from_str(timezone).ok().zip(Utc.timestamp_millis_opt(now_ms).single()) else {
        return false;
    };
    let local = now.with_timezone(&timezone);
    let minute = local.hour() * 60 + local.minute();
    let start = u32::from(period.start_hour) * 60 + u32::from(period.start_minute);
    let end = u32::from(period.end_hour) * 60 + u32::from(period.end_minute);
    (start..=end).contains(&minute)
}

/// One minute of independent meter protection. The caller supplies the meter
/// sample so simulator replays exercise exactly this production attribution
/// and persistence code without inventing a second accounting implementation.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn money_breaker_tick_with_meter(
    site: &str,
    policy: &FlexPolicy,
    control: &dyn SchedulerControl,
    state: &OctopusStateStore,
    history: Option<&dyn HistoryStore>,
    notifications: &NotificationDispatcher,
    telemetry: &Telemetry,
    now_ms: i64,
) -> Vec<String> {
    let groups = match control.read_scheduler_groups().await {
        Ok(groups) => groups,
        Err(error) => return vec![format!("money breaker scheduler read: {error}")],
    };
    let counter_kwh = meter_value(telemetry, "gridConsumption");
    // FoxESS reports power in kW, as it does generationPower; integrating it
    // is deliberately a fallback only when the cumulative meter is absent.
    let power_kw = meter_value(telemetry, "gridConsumptionPower");
    let meter_source = counter_kwh
        .map(|_| MeterSource::GridConsumption)
        .or_else(|| power_kw.map(|_| MeterSource::GridConsumptionPower));
    let mut breaker = state.money_breaker(site);
    let mut active_cause = None;
    let previous = breaker.last_meter.clone();
    let elapsed_hours = previous.as_ref().map_or(0.0, |previous| {
        (now_ms.saturating_sub(previous.at_ms) as f64 / 3_600_000.0).max(0.0)
    });
    let imported_kwh = match (
        counter_kwh,
        previous.as_ref().and_then(|sample| sample.counter_kwh),
    ) {
        (Some(current), Some(previous)) if current >= previous => current - previous,
        (Some(_), _) => 0.0, // first counter sample or meter reset
        (None, _) => {
            previous
                .as_ref()
                .and_then(|sample| sample.power_kw)
                .or(power_kw)
                .unwrap_or(0.0)
                * elapsed_hours
        }
    };
    breaker.last_meter = Some(MeterSample {
        at_ms: now_ms,
        counter_kwh,
        power_kw,
    });
    if let Some(source) = meter_source {
        breaker.meter_source = Some(source);
    }

    let active = state
        .ledger(site)
        .into_iter()
        // FoxESS groups are dateless. A deliberately bad early write must be
        // charged to its future receipt, but an older identical receipt must
        // never steal attribution from today's matching event. The nearest
        // unexpired event is the only safe match for either case.
        .filter(|entry| {
            entry
                .event
                .as_ref()
                .is_some_and(|event| event.end_ms >= now_ms)
        })
        .filter(|entry| {
            groups.iter().any(|group| {
                control.receipt_matches(&entry.receipt, group)
                    && control.observed_period(group).is_some_and(|period| scheduler_group_active(&period, now_ms, &policy.timezone))
            })
        })
        .min_by_key(|entry| {
            entry
                .event
                .as_ref()
                .map(|event| event.start_ms)
                .unwrap_or(i64::MAX)
        });
    if let Some(entry) = active {
        let event = entry.event.expect("checked above");
        let work_mode = groups
            .iter()
            .find_map(|group| {
                let period = control.observed_period(group)?;
                (control.receipt_matches(&entry.receipt, group)
                    && scheduler_group_active(&period, now_ms, &policy.timezone))
                    .then_some(period.work_mode)
            })
            .unwrap_or_else(|| "unknown".into());
        active_cause = Some(format!("{} {work_mode}", event.code));
        let credited_before = breaker
            .credited_by_event
            .get(&entry.event_code)
            .copied()
            .unwrap_or_default();
        let credited = credited_import_kwh(
            &event,
            entry.booked && !state.site(site).get(&entry.event_code)
                .and_then(|state| state.happy_hour.as_ref())
                .is_some_and(|booking| booking.cancelled),
            now_ms,
            imported_kwh,
            credited_before,
            &policy.timezone,
        );
        *breaker
            .credited_by_event
            .entry(entry.event_code.clone())
            .or_default() += credited;
        let paid = (imported_kwh - credited).max(0.0);
        if paid > 0.0 {
            breaker.paid_samples.push(PaidImportSample {
                at_ms: now_ms,
                kwh: paid,
            });
        }
    }
    let rolling_start = now_ms.saturating_sub(24 * 60 * 60 * 1_000);
    breaker
        .paid_samples
        .retain(|sample| sample.at_ms >= rolling_start);
    breaker.paid_kwh = breaker.paid_samples.iter().map(|sample| sample.kwh).sum();
    breaker.max_paid_kwh = breaker.max_paid_kwh.max(breaker.paid_kwh);
    breaker.paid_cost_gbp = breaker.paid_kwh * IOG_RATE_GBP_PER_KWH;
    let trip_now = !breaker.tripped && breaker.paid_kwh > MONEY_BREAKER_LIMIT_KWH;
    if trip_now {
        breaker.tripped = true;
        breaker.tripped_at_ms = Some(now_ms);
        breaker.trip_paid_kwh = breaker.paid_kwh;
        breaker.trip_paid_cost_gbp = breaker.paid_cost_gbp;
        breaker.reason = Some(format!(
            "{} caused paid automation import {:.3} kWh to exceed the {:.2} kWh rolling 24-hour limit",
            active_cause.unwrap_or_else(|| "active automation group".into()),
            breaker.paid_kwh,
            MONEY_BREAKER_LIMIT_KWH,
        ));
    }
    if let Err(error) = state.update_money_breaker(site, |stored| *stored = breaker.clone()) {
        return vec![format!("money breaker durable state: {error}")];
    }
    if !breaker.tripped {
        return Vec::new();
    }

    if trip_now {
        let source = match breaker.meter_source {
            Some(MeterSource::GridConsumption) => "gridConsumption cumulative meter",
            Some(MeterSource::GridConsumptionPower) => "gridConsumptionPower integration fallback",
            None => "no usable FoxESS meter value",
        };
        let detail = format!(
            "TRIPPED: {:.3} kWh paid automation import (£{:.2} at IOG); meter: {source}",
            breaker.paid_kwh, breaker.paid_cost_gbp,
        );
        record_flex_audit(
            history,
            site,
            "money_breaker",
            "breaker_trip",
            "tripped",
            false,
            &detail,
            now_ms,
        );
        notify_control_outcome(
            notifications,
            site,
            "money_breaker",
            "money_breaker_tripped",
            &detail,
            now_ms,
        );
    }

    let events = state.site(site);
    let pending: Vec<_> = state
        .ledger(site)
        .into_iter()
        .filter(|entry| control.owns_receipt(&entry.receipt))
        .filter(|entry| {
            trip_now
                || events.get(&entry.event_code).map_or_else(
                    // A lost event record must not hide a ledger-owned group.
                    || groups.iter().any(|group| control.receipt_matches(&entry.receipt, group)),
                    |event| !event.cleanup_terminal || event.receipt.is_some(),
                )
        })
        .collect();
    if !trip_now
        && !pending.is_empty()
        && breaker.cleanup_retry_after_ms.is_some_and(|retry| now_ms < retry)
    {
        return Vec::new();
    }

    // Do not reuse policy.dry_run here: an emergency breaker cleanup must be
    // live even if configuration changed after the unsafe write. This is the
    // same receipt-bound SchedulerControl cleanup path used by ordinary event
    // expiry, applied to every ledger-owned automation group.
    let mut failures = Vec::new();
    for entry in pending {
        let failure = match control.cleanup_schedule_group(&entry.receipt, false).await {
            Ok(SchedulerCleanupResult::Removed | SchedulerCleanupResult::AlreadyAbsent) => {
                state
                    .update_site(site, |events| {
                        if let Some(event) = events.get_mut(&entry.event_code) {
                            event.cleanup_terminal = true;
                            event.schedule_decided = true;
                            event.receipt = None;
                        }
                    })
                    .err()
                    .map(|error| format!("{}: persist breaker cleanup: {error}", entry.event_code))
            }
            Ok(result) => Some(format!(
                "{}: breaker cleanup returned {result:?}", entry.event_code
            )),
            Err(error) => Some(format!("{}: breaker cleanup: {error}", entry.event_code)),
        };
        record_flex_audit(
            history,
            site,
            &entry.event_code,
            if trip_now {
                "breaker_cleanup"
            } else {
                "breaker_cleanup_retry"
            },
            if failure.is_some() { "failed" } else { "removed" },
            false,
            failure.as_deref().unwrap_or("money breaker removed ledger-owned automation group"),
            now_ms,
        );
        if let Some(failure) = failure {
            failures.push(failure);
        }
    }
    let first_failure = breaker.cleanup_failures == 0 && !failures.is_empty();
    if !failures.is_empty() || breaker.cleanup_failures != 0 || breaker.cleanup_retry_after_ms.is_some() {
        if let Err(error) = state.update_money_breaker(site, |stored| {
            if failures.is_empty() {
                stored.cleanup_failures = 0;
                stored.cleanup_retry_after_ms = None;
            } else {
                stored.cleanup_failures = stored.cleanup_failures.saturating_add(1);
                let minutes = (1_i64 << (stored.cleanup_failures - 1).min(4)).min(15);
                stored.cleanup_retry_after_ms = Some(now_ms.saturating_add(minutes * 60_000));
            }
        }) {
            failures.push(format!("money breaker durable cleanup retry: {error}"));
        }
    }
    if first_failure {
        notify_control_outcome(
            notifications,
            site,
            "money_breaker",
            "money_breaker_cleanup_failed",
            &failures.join("; "),
            now_ms,
        );
    }

    failures
}

fn spawn_money_breaker(
    site: String,
    policy: FlexPolicy,
    control: Arc<dyn SchedulerControl>,
    state: Arc<OctopusStateStore>,
    history: Option<Arc<dyn HistoryStore>>,
    notifications: NotificationDispatcher,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        tracing::info!(site, "money breaker started");
        loop {
            let now = now_ms() as i64;
            match control.read_live_telemetry().await {
                Ok(telemetry) => {
                    let failures = money_breaker_tick_with_meter(
                        &site,
                        &policy,
                        control.as_ref(),
                        &state,
                        history.as_deref(),
                        &notifications,
                        &telemetry,
                        now,
                    )
                    .await;
                    if !failures.is_empty() {
                        tracing::warn!(site, error = %failures.join("; "), "money breaker needs retry");
                    }
                }
                Err(error) => {
                    tracing::warn!(site, error = %error, "money breaker meter read failed")
                }
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    })
}

/// L1 hardware watchdog. It is intentionally independent of the event fetch
/// and planner; only durable write receipts authorize a removal. The initial
/// scheduler read is one request per run, and foreign/owner groups are never
/// passed to the cleanup path.
pub(crate) async fn watchdog_tick(
    site: &str,
    policy: &FlexPolicy,
    control: &dyn SchedulerControl,
    state: &OctopusStateStore,
    history: Option<&dyn HistoryStore>,
    notifications: &NotificationDispatcher,
    now_ms: i64,
) -> Vec<String> {
    let groups = match control.read_scheduler_groups().await {
        Ok(groups) => groups,
        Err(error) => return vec![format!("watchdog scheduler read: {error}")],
    };
    let timezone = match Tz::from_str(&policy.timezone) {
        Ok(timezone) => timezone,
        Err(_) => return vec!["watchdog unknown inverter timezone".into()],
    };
    let today = match Utc.timestamp_millis_opt(now_ms).single() {
        Some(now) => now.with_timezone(&timezone).date_naive().to_string(),
        None => return vec!["watchdog invalid current timestamp".into()],
    };
    let event_state = state.site(site);
    let ledger = state.ledger(site);
    // Repeated events can legitimately produce byte-identical dateless groups.
    // A current receipt therefore protects its matching group from an older,
    // append-only receipt. Without this, an old Power Down receipt deletes the
    // newly admitted Power Down before it can become active.
    let mut failures = Vec::new();
    for entry in &ledger {
        // Ordinary same-day lifecycle cleanup keeps its established audit and
        // retry path. A future-date state record is deliberately not exempt:
        // it is the guard-bypass stray group the watchdog must contain.
        if event_state.contains_key(&entry.event_code) && entry.event_local_date == today {
            continue;
        }
        let present = groups
            .iter()
            .any(|group| control.receipt_matches(&entry.receipt, group));
        if !present || (entry.event_local_date == today && now_ms <= entry.event_end_ms) {
            continue;
        }
        // Ledger entries survive forever and multiple event days may have the
        // same dateless raw period. Only the newest matching receipt owns the
        // period; an older receipt must not delete today's replacement.
        if ledger.iter().any(|newer| {
            newer.event_end_ms > entry.event_end_ms
                && groups
                    .iter()
                    .any(|group| control.receipt_matches(&newer.receipt, group))
        }) {
            continue;
        }
        match control.cleanup_schedule_group(&entry.receipt, false).await {
            Ok(SchedulerCleanupResult::Removed | SchedulerCleanupResult::AlreadyAbsent) => {
                record_flex_audit(
                    history,
                    site,
                    &entry.event_code,
                    "watchdog_removed",
                    "removed",
                    false,
                    "watchdog removed a ledger-owned group outside its event",
                    now_ms,
                );
                notify_control_outcome(
                    notifications,
                    site,
                    &entry.event_code,
                    "watchdog_removed",
                    "watchdog removed a stale automation scheduler group",
                    now_ms,
                );
            }
            Ok(other) => {
                let detail = format!("watchdog cleanup returned {other:?}");
                record_flex_audit(
                    history,
                    site,
                    &entry.event_code,
                    "watchdog_removed",
                    "not_removed",
                    false,
                    &detail,
                    now_ms,
                );
                failures.push(format!("{}: {detail}", entry.event_code));
            }
            Err(error) => failures.push(format!("{}: watchdog cleanup: {error}", entry.event_code)),
        }
    }
    failures
}

fn spawn_scheduler_watchdog(
    site: String,
    policy: FlexPolicy,
    control: Arc<dyn SchedulerControl>,
    state: Arc<OctopusStateStore>,
    history: Option<Arc<dyn HistoryStore>>,
    notifications: NotificationDispatcher,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        tracing::info!(site, "scheduler watchdog started");
        loop {
            let failures = watchdog_tick(
                &site,
                &policy,
                control.as_ref(),
                &state,
                history.as_deref(),
                &notifications,
                now_ms() as i64,
            )
            .await;
            if !failures.is_empty() {
                tracing::warn!(site, error = %failures.join("; "), "scheduler watchdog needs retry");
            }
            tokio::time::sleep(Duration::from_secs(5 * 60)).await;
        }
    })
}

fn record_expired_scheduler_alert(
    history: Option<&dyn HistoryStore>,
    site: &str,
    device: &str,
    cleanup: &CleanupDecision,
    active: bool,
    ts_ms: i64,
) {
    if !cleanup.past_deadline {
        return;
    }
    if let Some(history) = history {
        let code = AlertCode::TemporarySchedulerGroupExpired;
        history.record_alert(AlertRecord {
            site: site.to_owned(),
            device: device.to_owned(),
            code: code.code().to_owned(),
            severity: code.severity().code().to_owned(),
            message: format!("{} (event {})", code.message(), cleanup.event_code),
            active,
            ts_ms,
        });
    }
}

fn record_owner_edited_scheduler_alert(
    history: Option<&dyn HistoryStore>,
    site: &str,
    device: &str,
    cleanup: &CleanupDecision,
    ts_ms: i64,
) {
    if let Some(history) = history {
        let code = AlertCode::TemporarySchedulerGroupOwnerEdited;
        history.record_alert(AlertRecord {
            site: site.to_owned(),
            device: device.to_owned(),
            code: code.code().to_owned(),
            severity: code.severity().code().to_owned(),
            message: format!(
                "group from {} was edited and is no longer managed by the automation — it will repeat daily until removed",
                cleanup.event_code
            ),
            active: true,
            ts_ms,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn record_flex_audit(
    history: Option<&dyn HistoryStore>,
    site: &str,
    event_code: &str,
    action: &str,
    outcome: &str,
    dry_run: bool,
    details: &str,
    ts_ms: i64,
) {
    if let Some(history) = history {
        history.record_flex_audit(FlexAuditRecord {
            site: site.to_owned(),
            event_code: event_code.to_owned(),
            action: action.to_owned(),
            outcome: outcome.to_owned(),
            dry_run,
            details: details.to_owned(),
            ts_ms,
        });
    }
}

fn telemetry_has_usable_data(telemetry: &Telemetry) -> bool {
    telemetry.pv_power_w.is_some_and(|value| value.is_finite())
        || telemetry
            .battery_soc_pct
            .is_some_and(|value| value.is_finite())
        || telemetry
            .inverter_power_w
            .is_some_and(|value| value.is_finite())
        || telemetry.extra.values().any(|value| value.is_finite())
}

/// Diff one unit's state using only conditions whose input was present. Codes
/// absent from `evaluated` retain their prior state and emit no false clear.
fn detect_alert_edges(
    previous: &mut BTreeSet<AlertCode>,
    evaluation: AlertEvaluation,
) -> Vec<(AlertCode, bool)> {
    let raised: Vec<_> = evaluation.active.difference(previous).copied().collect();
    let cleared: Vec<_> = previous
        .intersection(&evaluation.evaluated)
        .filter(|code| !evaluation.active.contains(code))
        .copied()
        .collect();

    for code in &evaluation.evaluated {
        if evaluation.active.contains(code) {
            previous.insert(*code);
        } else {
            previous.remove(code);
        }
    }

    raised
        .into_iter()
        .map(|code| (code, true))
        .chain(cleared.into_iter().map(|code| (code, false)))
        .collect()
}

/// Pure poll-pacing transition. Success restores the base cadence. Each
/// consecutive failure uses base, then doubles the previous retry delay up to
/// the 15-minute cap.
fn next_poll_delay(
    base: Duration,
    current_backoff: Option<Duration>,
    read_succeeded: bool,
) -> (Duration, Option<Duration>) {
    if read_succeeded {
        return (base, None);
    }
    let next = current_backoff
        .map_or(base, |delay| delay.saturating_mul(2))
        .min(MAX_RETRY_DELAY);
    (next, Some(next))
}

/// Warn while retry delay is growing, then periodically once it has capped.
/// Keeping this pure makes the no-silence guarantee testable without waiting.
fn should_warn_for_poll_failure(
    consecutive_failures: u64,
    failing_for: Duration,
    since_last_warning: Option<Duration>,
    backoff_changed: bool,
) -> bool {
    consecutive_failures > 0
        && (backoff_changed
            || (failing_for >= FAILURE_WARNING_INTERVAL
                && since_last_warning.is_none_or(|elapsed| elapsed >= FAILURE_WARNING_INTERVAL)))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
type TestOctopusFactory = Arc<dyn Fn(&OctopusSiteCfg, Option<String>) -> Result<Arc<dyn FlexEventSource>, String> + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    struct ConfigCommitFixture {
        _dir: tempfile::TempDir,
        path: PathBuf,
        original: Vec<u8>,
        supervisor: Arc<Supervisor>,
        poll_id: tokio::task::Id,
    }

    impl ConfigCommitFixture {
        fn new() -> Self {
            use crate::adapters::toml_config::TomlConfig;

            struct FailingConfigStore(TomlConfig);
            impl ConfigStore for FailingConfigStore {
                fn config_path(&self) -> Option<PathBuf> {
                    self.0.config_path()
                }

                fn save(&self, _: &AppConfig) -> anyhow::Result<()> {
                    anyhow::bail!("injected config write failure");
                }
            }

            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let cfg = TomlConfig::parse(r#"
                [[site]]
                id = "example-site"
                name = "Example site"

                [[inverter]]
                site = "example-site"
                id = "example-inverter"
                name = "Example inverter"
                manufacturer = "Example vendor"
                model = "Example model"
                [inverter.source]
                type = "modbus_tcp"
                host = "192.0.2.20"
                port = 502
                map = "example-model"

                [models.example-model]
                "#).unwrap();
            let disk = TomlConfig { path: path.clone() };
            disk.save(&cfg).unwrap();
            let original = std::fs::read(&path).unwrap();
            let cfg = Arc::new(RwLock::new(cfg));
            let supervisor = Arc::new(Supervisor::new(
                cfg.clone(), WsApi::new(cfg), Arc::new(FailingConfigStore(disk)),
                None, NotificationDispatcher::disabled(), InstanceMode::production(),
            ));
            supervisor.reconcile();
            let poll_id = supervisor.running.lock().unwrap()
                .polls["example-site::example-inverter"]._handle.0.id();
            Self { _dir: dir, path, original, supervisor, poll_id }
        }

        fn assert_file_and_tasks_unchanged(&self) {
            assert_eq!(std::fs::read(&self.path).unwrap(), self.original);
            let running = self.supervisor.running.lock().unwrap();
            assert_eq!(running.polls.len(), 1);
            let handle = &running.polls["example-site::example-inverter"]._handle.0;
            assert_eq!(handle.id(), self.poll_id);
            assert!(!handle.is_finished());
        }
    }

    #[tokio::test]
    async fn failed_site_and_model_api_saves_preserve_config_file_and_poll_task() {
        use axum::{Extension, body::Body, http::{Request, StatusCode}};
        use crate::adapters::{auth, axle::AxleClientFactory, rest_api};
        use tower::ServiceExt;

        let fixture = ConfigCommitFixture::new();
        let app = rest_api::routes(
            fixture.supervisor.clone(), None, None, fixture.supervisor.clone(), Arc::new(AxleClientFactory),
        ).layer(Extension(auth::decide(auth::Ingress::AdminNetwork, None)));
        for (method, path) in [
            ("DELETE", "/api/plants/example-site"),
            ("DELETE", "/api/models/example-model"),
        ] {
            let response = app.clone().oneshot(Request::builder().method(method).uri(path)
                .body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            fixture.assert_file_and_tasks_unchanged();
            let live = fixture.supervisor.snapshot();
            assert_eq!(live.sites[0].id, "example-site");
            assert!(live.models.contains_key("example-model"), "{path} changed the live model map");
        }
    }

    #[tokio::test]
    async fn failed_topology_save_preserves_sites_orphans_file_and_poll_task() {
        let fixture = ConfigCommitFixture::new();
        let mut live = fixture.supervisor.snapshot();
        live.orphans.append(&mut live.sites[0].inverters);
        let result = fixture.supervisor.commit_topology(live.sites, live.orphans);
        assert_eq!(result.unwrap_err(), "injected config write failure");
        fixture.assert_file_and_tasks_unchanged();
        let live = fixture.supervisor.snapshot();
        assert_eq!(live.sites[0].inverters[0].id, "example-inverter");
        assert!(live.orphans.is_empty());
    }

    fn modbus_source() -> DataSource {
        DataSource::ModbusTcp {
            host: "127.0.0.1".into(),
            port: 502,
            unit: 1,
            map: "test".into(),
        }
    }

    fn mqtt_source() -> DataSource {
        DataSource::Mqtt {
            host: "127.0.0.1".into(),
            port: 1883,
            base_topic: "test".into(),
            map: "test".into(),
            stale_after_secs: None,
            username: None,
            password: None,
        }
    }

    fn foxess_source(poll_ms: Option<u64>) -> DataSource {
        DataSource::FoxessCloud {
            device_sn: "FOX-123".into(),
            api_key: "${FOXESS_API_KEY}".into(),
            poll_ms,
            pv_source: Default::default(),
        }
    }

    fn octopus_policy() -> OctopusSiteCfg {
        OctopusSiteCfg {
            api_key: "${PATH}".into(),
            account_number: "A-TEST".into(),
            supply_point: "1234567890123".into(),
            max_happy_hours_per_weekend: 2,
            policy: crate::domain::FlexPolicy {
                auto_join: false,
                dry_run: true,
                charge_power_w: Some(4_000.0),
                discharge_power_w: None,
                free_import_cap_kwh: Some(16.0),
                target_soc_pct: Some(90.0),
                discharge_floor_soc_pct: None,
                timezone: "Europe/London".into(),
                actions: crate::domain::FlexActionMap::default(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn startup_test_store(name: &str) -> (PathBuf, OctopusStateStore) {
        let path =
            std::env::temp_dir().join(format!("bess-octopus-{name}-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let store = OctopusStateStore::load(path.clone()).unwrap();
        (path, store)
    }

    fn test_octopus_client() -> OctopusClient {
        OctopusClient::from_config(&octopus_policy()).unwrap()
    }

    #[derive(Debug, Default)]
    pub(super) struct MaintenanceControl {
        cleanups: Mutex<usize>,
        reads: Mutex<usize>,
        meter_reads: Mutex<usize>,
    }

    #[async_trait]
    impl SchedulerControl for MaintenanceControl {
        async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>> {
            *self.reads.lock().unwrap() += 1;
            Ok(Vec::new())
        }

        async fn read_live_telemetry(&self) -> anyhow::Result<Telemetry> {
            *self.meter_reads.lock().unwrap() += 1;
            anyhow::bail!("offline test meter unavailable")
        }

        async fn append_schedule_group_durable(
            &self,
            _: &crate::domain::IntendedScheduleGroup,
            _: bool,
            _: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync),
        ) -> anyhow::Result<SchedulerApplyResult> {
            panic!("an unavailable Octopus client must never write a new schedule")
        }

        async fn cleanup_schedule_group(
            &self,
            _: &SchedulerReceipt,
            dry_run: bool,
        ) -> anyhow::Result<SchedulerCleanupResult> {
            assert!(!dry_run);
            let mut calls = self.cleanups.lock().unwrap();
            *calls += 1;
            if *calls == 1 {
                // Startup tries first; the normal cleanup-only tick must retry.
                anyhow::bail!("offline test startup cleanup needs retry");
            }
            Ok(SchedulerCleanupResult::Removed)
        }

        fn device_sn(&self) -> &str { "OFFLINE-MAINTENANCE" }
    }

    #[tokio::test]
    async fn unavailable_octopus_supervisor_keeps_startup_cleanup_watchdog_and_breaker() {
        const MISSING: &str = "BESS_TEST_SUPERVISOR_UNSET_ACCOUNT";
        std::env::remove_var(MISSING);
        let (path, store) = startup_test_store("unavailable-supervisor");
        let now = now_ms() as i64;
        let today = Utc.timestamp_millis_opt(now).unwrap()
            .with_timezone(&chrono_tz::Europe::London).date_naive().to_string();
        store.update_site("site-1", |events| {
            events.insert("EXPIRED".into(), DurableOctopusEvent {
                end_ms: now - 1, cleanup_deadline_ms: now - 1,
                receipt: Some(expired_receipt()), ..DurableOctopusEvent::default()
            });
        }).unwrap();
        let ledger = AutomationLedgerEntry {
            event_code: "EXPIRED".into(), event_local_date: today,
            event_end_ms: now - 1, event: None, booked: true, receipt: expired_receipt(),
        };
        store.append_ledger("site-1", ledger.clone()).unwrap();
        drop(store);
        let mut policy = octopus_policy();
        policy.account_number = format!("${{{MISSING}}}");
        policy.auto_join = true;
        policy.dry_run = false;
        policy.state_path = path.to_string_lossy().into_owned();
        let cfg = AppConfig {
            auth: None,
            tailnet: None,
            cf_access: None,
            server: crate::ports::ServerCfg { ws_addr: "127.0.0.1:0".into(), poll_ms: 1_000, ui_dir: None, },
            history: None, alerts: None, notify: None, narrative: None,
            sites: vec![Site {
                id: "site-1".into(), name: "Offline".into(), meta: Default::default(),
                alert_rules: vec![], vpp: None, octopus: Some(policy), energy_provider: None, tariff: None,
                peripherals: vec![], inverters: vec![],
            }],
            orphans: vec![], models: BTreeMap::new(),
        };
        let cfg = Arc::new(RwLock::new(cfg));
        let api = WsApi::new(Arc::clone(&cfg));
        let config_store = Arc::new(crate::adapters::toml_config::TomlConfig {
            path: path.with_extension("unused.toml"),
        });
        let mut supervisor = Supervisor::new(
            cfg, api, config_store, None, NotificationDispatcher::disabled(), InstanceMode::production(),
        );
        let control = Arc::new(MaintenanceControl::default());
        // Per-supervisor fake boundary: no process-global hooks or network I/O.
        supervisor.control_override = Some(control.clone());
        supervisor.reconcile();
        let (poll_id, watchdog_id, breaker_id, sig) = {
            let running = supervisor.running.lock().unwrap();
            let task = running.octopus.get("site-1").expect("maintenance tasks retained on construction failure");
            (task._handle.0.id(), task._watchdog.0.id(), task._breaker.0.id(), task.sig.clone())
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if *control.cleanups.lock().unwrap() == 2
                    && *control.reads.lock().unwrap() >= 2
                    && *control.meter_reads.lock().unwrap() >= 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("startup purge, normal cleanup, watchdog and breaker all executed");
        let state = supervisor.octopus_state_store(path.to_str().unwrap()).unwrap();
        assert!(state.site("site-1").is_empty(), "expired receipt cleaned, no joins/bookings recorded");
        assert_eq!(state.ledger("site-1"), vec![ledger]);
        assert!(supervisor.events_for_site("site-1").unwrap_err().contains("account_number"));
        supervisor.reconcile();
        {
            let running = supervisor.running.lock().unwrap();
            let task = &running.octopus["site-1"];
            assert_eq!(task.sig, sig);
            assert_eq!(task._handle.0.id(), poll_id);
            assert_eq!(task._watchdog.0.id(), watchdog_id);
            assert_eq!(task._breaker.0.id(), breaker_id);
            assert!(!task._handle.0.is_finished());
            assert!(!task._watchdog.0.is_finished());
            assert!(!task._breaker.0.is_finished());
        }
        assert_eq!(*supervisor.unavailable_mutations.lock().unwrap(), 0, "no join or booking attempted");
        let unavailable = UnavailableOctopusSource {
            health: Mutex::default(),
            was_octopus: true,
            error: "account_number unavailable".into(), mutations: None,
        };
        assert!(unavailable.join("new-event").await.is_err());
        assert!(unavailable.book("new-event").await.is_err());
        drop(supervisor);
        drop(state);
        std::fs::remove_file(path).unwrap();
    }

    struct EmptyFlexSource;

    #[async_trait]
    impl FlexEventSource for EmptyFlexSource {
        async fn events(&self) -> Result<Vec<FlexEvent>, String> {
            Ok(Vec::new())
        }

        async fn join(&self, _: &str) -> Result<(), FlexMutationError> {
            unreachable!("an empty event source cannot be asked to join")
        }

        async fn book(&self, _: &str) -> Result<(), FlexMutationError> {
            unreachable!("an empty event source cannot be asked to book")
        }
    }

    /// A deliberately tiny scheduler boundary for action-path tests.  It
    /// records no device mutation: the assertion is about what the production
    /// action runner durably records before/after that boundary.
    struct AppliedSchedulerControl;

    #[async_trait]
    impl SchedulerControl for AppliedSchedulerControl {
        async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>> {
            Ok(Vec::new())
        }

        async fn append_schedule_group_durable(
            &self,
            _: &crate::domain::IntendedScheduleGroup,
            _: bool,
            persist_before_write: &(
                 dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync
             ),
        ) -> anyhow::Result<SchedulerApplyResult> {
            let receipt = expired_receipt();
            persist_before_write(&receipt)?;
            Ok(SchedulerApplyResult::Applied(receipt))
        }

        async fn cleanup_schedule_group(
            &self,
            _: &SchedulerReceipt,
            _: bool,
        ) -> anyhow::Result<SchedulerCleanupResult> {
            Ok(SchedulerCleanupResult::AlreadyAbsent)
        }

        fn device_sn(&self) -> &str {
            "TEST-SCHEDULER"
        }
    }

    struct ObservationSchedulerControl {
        observations: Mutex<std::collections::VecDeque<Vec<serde_json::Value>>>,
    }

    struct WatchdogSchedulerControl {
        groups: Mutex<Vec<serde_json::Value>>,
        reads: Mutex<u8>,
    }

    #[async_trait]
    impl SchedulerControl for WatchdogSchedulerControl {
        async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>> {
            *self.reads.lock().unwrap() += 1;
            Ok(self.groups.lock().unwrap().clone())
        }

        async fn append_schedule_group_durable(
            &self,
            _: &crate::domain::IntendedScheduleGroup,
            _: bool,
            _: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync),
        ) -> anyhow::Result<SchedulerApplyResult> {
            unreachable!("watchdog test never writes")
        }

        async fn cleanup_schedule_group(
            &self,
            receipt: &SchedulerReceipt,
            _: bool,
        ) -> anyhow::Result<SchedulerCleanupResult> {
            let mut groups = self.groups.lock().unwrap();
            let before = groups.len();
            groups.retain(|group| !receipt.matches_group(group));
            Ok(if groups.len() < before {
                SchedulerCleanupResult::Removed
            } else {
                SchedulerCleanupResult::AlreadyAbsent
            })
        }

        fn device_sn(&self) -> &str {
            "TEST-WATCHDOG"
        }
    }

    #[async_trait]
    impl SchedulerControl for ObservationSchedulerControl {
        async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>> {
            Ok(self
                .observations
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_default())
        }

        async fn append_schedule_group_durable(
            &self,
            _: &crate::domain::IntendedScheduleGroup,
            _: bool,
            _: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync),
        ) -> anyhow::Result<SchedulerApplyResult> {
            unreachable!("observation test never writes")
        }

        async fn cleanup_schedule_group(
            &self,
            _: &SchedulerReceipt,
            _: bool,
        ) -> anyhow::Result<SchedulerCleanupResult> {
            unreachable!("observation test never cleans")
        }

        fn device_sn(&self) -> &str {
            "TEST-OBSERVER"
        }
    }

    fn expired_receipt() -> SchedulerReceipt {
        serde_json::from_value(serde_json::json!({
            "group": {"workMode": "ForceCharge"},
            "verified_index": 0
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn orphaned_0110_group_is_removed_on_first_watchdog_run() {
        // Real 01/10 23:11 shape: the dateless 11:00 group remains on FoxESS,
        // its event state is gone, and only the append-only automation ledger
        // still proves that the group belongs to us.
        let (path, store) = startup_test_store("orphan-watchdog");
        let group = serde_json::json!({
            "startHour": 11, "startMinute": 0, "endHour": 12, "endMinute": 0,
            "workMode": "ForceCharge", "extraParam": {"fdPwr": 10500.0, "fdSoc": 90.0}
        });
        let receipt: SchedulerReceipt = serde_json::from_value(serde_json::json!({
            "group": group, "verified_index": 0
        }))
        .unwrap();
        store
            .append_ledger(
                "site-a",
                AutomationLedgerEntry {
                    event_code: "EVENT_916_011026".into(),
                    event_local_date: "2026-10-01".into(),
                    event_end_ms: chrono::TimeZone::with_ymd_and_hms(
                        &chrono::Utc,
                        2026,
                        10,
                        1,
                        12,
                        0,
                        0,
                    )
                    .single()
                    .unwrap()
                    .timestamp_millis(),
                    event: None,
                    booked: false,
                    receipt,
                },
            )
            .unwrap();
        assert!(
            store.site("site-a").is_empty(),
            "orphan must have no event state"
        );
        let control = WatchdogSchedulerControl {
            groups: Mutex::new(vec![group]),
            reads: Mutex::new(0),
        };
        let now = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 1, 23, 11, 0)
            .single()
            .unwrap()
            .timestamp_millis();

        let failures = watchdog_tick(
            "site-a",
            &octopus_policy(),
            &control,
            &store,
            None,
            &NotificationDispatcher::disabled(),
            now,
        )
        .await;

        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(
            *control.reads.lock().unwrap(),
            1,
            "one FoxESS read per watchdog run"
        );
        assert!(
            control.groups.lock().unwrap().is_empty(),
            "orphan survives first watchdog run"
        );
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    fn flex_event(
        kind: FlexEventKind,
        joined: bool,
        capacity_status: FlexCapacityStatus,
        start_ms: i64,
        end_ms: i64,
    ) -> FlexEvent {
        FlexEvent {
            code: "EVENT-1".into(),
            name: "Flex event".into(),
            start_ms,
            end_ms,
            kind,
            joined,
            provider: "octopus".into(),
            upstream_confirmed: joined,
            octopus_confirmed: joined,
            capacity_status,
            reward_points_per_kwh: None,
        }
    }

    fn happy_hour_fixture(date: &str, hour: u8, joined: bool) -> FlexEvent {
        let start = chrono::DateTime::parse_from_rfc3339(&format!("{date}T{hour:02}:00:00Z"))
            .unwrap().timestamp_millis();
        FlexEvent {
            code: format!("WHH-{date}-{hour}"),
            ..flex_event(FlexEventKind::WeekendHappyHour, joined,
                FlexCapacityStatus::Available, start, start + 3_600_000)
        }
    }

    fn booking_codes(plan: &OctopusTickPlan) -> Vec<String> {
        plan.events.iter().filter(|decision| decision.commitment == Some(EventCommitment::Book))
            .map(|decision| decision.event.code.clone()).collect()
    }

    struct BookingSource {
        event: Mutex<FlexEvent>,
        books: Mutex<u32>,
    }

    #[async_trait]
    impl FlexEventSource for BookingSource {
    fn capabilities(&self) -> crate::ports::ProviderCapabilities {
        crate::ports::ProviderCapabilities {
            requires_join: true,
            supports_booking: true,
            weekly_booking_limit: Some(2),
            ..Default::default()
        }
    }

        async fn events(&self) -> Result<Vec<FlexEvent>, String> {
            Ok(vec![self.event.lock().unwrap().clone()])
        }
        async fn join(&self, _: &str) -> Result<(), FlexMutationError> {
            panic!("Happy Hours must use book");
        }
        async fn book(&self, _: &str) -> Result<(), FlexMutationError> {
            *self.books.lock().unwrap() += 1;
            Ok(()) // Deliberately does not change the next listing.
        }
    }

    #[derive(Default)]
    struct BookingControl {
        writes: Mutex<Vec<crate::domain::IntendedScheduleGroup>>,
    }

    #[async_trait]
    impl SchedulerControl for BookingControl {
        async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>> {
            Ok(Vec::new())
        }
        async fn append_schedule_group_durable(
            &self, group: &crate::domain::IntendedScheduleGroup, dry_run: bool,
            persist: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync),
        ) -> anyhow::Result<SchedulerApplyResult> {
            assert!(!dry_run);
            let receipt = expired_receipt();
            persist(&receipt)?;
            self.writes.lock().unwrap().push(group.clone());
            Ok(SchedulerApplyResult::Applied(receipt))
        }
        async fn cleanup_schedule_group(&self, _: &SchedulerReceipt, _: bool) -> anyhow::Result<SchedulerCleanupResult> {
            Ok(SchedulerCleanupResult::AlreadyAbsent)
        }
        fn device_sn(&self) -> &str { "OFFLINE-FIXTURE" }
    }

    #[tokio::test]
    async fn booking_waits_for_fresh_confirmation_across_restart_and_gmt_group() {
        let (path, store) = startup_test_store("confirmation");
        let mut policy = octopus_policy();
        policy.auto_join = true;
        policy.dry_run = false;
        let event = happy_hour_fixture("2026-10-25", 7, false);
        let now = event.start_ms - 3_600_000;
        let code = event.code.clone();
        let source = BookingSource { event: Mutex::new(event), books: Mutex::new(0) };
        let control = BookingControl::default();
        let cache = Arc::new(RwLock::new(HashMap::new()));
        // Disable L1 here: this pins the planner gate independently of L1.
        let context = OctopusTickContext::with_sim_faults(SimFaultConfig {
            bypass_hardware_guard: true, ..SimFaultConfig::default()
        });
        let notifications = NotificationDispatcher::disabled();
        let first = octopus_tick("site-1", &policy, &source, Some(&control), &store, &cache,
            None, &notifications, now, &context).await;
        assert!(first.failures.is_empty(), "{:?}", first.failures);
        assert_eq!(*source.books.lock().unwrap(), 1);
        assert!(store.site("site-1")[&code].joined);
        assert!(control.writes.lock().unwrap().is_empty(), "mutation response cannot authorise charging");
        let visible = cache.read().unwrap()["site-1"].clone().unwrap();
        assert!(visible[0].joined);
        assert!(!visible[0].octopus_confirmed);
        drop(store);
        let store = OctopusStateStore::load(path.clone()).unwrap();
        let waiting = octopus_tick("site-1", &policy, &source, Some(&control), &store, &cache,
            None, &notifications, now + 900_000, &context).await;
        assert!(waiting.failures.is_empty());
        assert_eq!(*source.books.lock().unwrap(), 1, "durable booking prevents a second token spend");
        assert!(control.writes.lock().unwrap().is_empty(), "durable joined cannot authorise charging");
        source.event.lock().unwrap().joined = true;
        // The planner must derive confirmation from raw joined even if this
        // source leaves its incoming octopus_confirmed field stale/false.
        let confirmed = octopus_tick("site-1", &policy, &source, Some(&control), &store, &cache,
            None, &notifications, now + 1_800_000, &context).await;
        assert!(confirmed.failures.is_empty(), "{:?}", confirmed.failures);
        assert_eq!(*source.books.lock().unwrap(), 1);
        let writes = control.writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert_eq!((writes[0].start_hour, writes[0].start_minute), (7, 0));
        assert_eq!((writes[0].end_hour, writes[0].end_minute), (7, 59));
        assert!(cache.read().unwrap()["site-1"].as_ref().unwrap()[0].octopus_confirmed);
        let persisted = store.site("site-1");
        let booking = persisted[&code].happy_hour.as_ref().expect("write must preserve booking evidence");
        assert!(booking.withheld_logged && booking.confirmed_logged);
        std::fs::remove_file(path).unwrap();
    }

    struct CancellationSource(Mutex<Result<Vec<FlexEvent>, String>>);

    #[async_trait]
    impl FlexEventSource for CancellationSource {
    fn capabilities(&self) -> crate::ports::ProviderCapabilities {
        crate::ports::ProviderCapabilities {
            requires_join: true,
            supports_booking: true,
            weekly_booking_limit: Some(2),
            ..Default::default()
        }
    }

        async fn events(&self) -> Result<Vec<FlexEvent>, String> { self.0.lock().unwrap().clone() }
        async fn join(&self, _: &str) -> Result<(), FlexMutationError> { panic!("must not join") }
        async fn book(&self, _: &str) -> Result<(), FlexMutationError> { panic!("must not rebook cancelled hour") }
    }

    struct CancellationControl {
        groups: Mutex<Vec<serde_json::Value>>,
        failures_left: Mutex<u8>,
    }

    #[async_trait]
    impl SchedulerControl for CancellationControl {
        async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>> {
            Ok(self.groups.lock().unwrap().clone())
        }
        async fn append_schedule_group_durable(
            &self, _: &crate::domain::IntendedScheduleGroup, _: bool,
            _: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync),
        ) -> anyhow::Result<SchedulerApplyResult> { panic!("must not recreate cancelled charge") }
        async fn cleanup_schedule_group(&self, receipt: &SchedulerReceipt, dry_run: bool)
            -> anyhow::Result<SchedulerCleanupResult> {
            if dry_run { return Ok(SchedulerCleanupResult::DryRun); }
            let mut remaining = self.failures_left.lock().unwrap();
            if *remaining > 0 {
                *remaining -= 1;
                anyhow::bail!("temporary FoxESS outage");
            }
            let mut groups = self.groups.lock().unwrap();
            let before = groups.len();
            groups.retain(|group| !receipt.matches_group(group));
            Ok(if before == groups.len() { SchedulerCleanupResult::AlreadyAbsent }
                else { SchedulerCleanupResult::Removed })
        }
        fn device_sn(&self) -> &str { "CANCELLATION-TEST" }
    }

    fn cancellation_fixture(store: &OctopusStateStore, event: &FlexEvent) -> serde_json::Value {
        record_happy_hour_booking(store, "site-1", event).unwrap();
        let group = serde_json::json!({
            "startHour": (event.start_ms / 3_600_000) % 24, "startMinute": 0,
            "endHour": (event.start_ms / 3_600_000) % 24, "endMinute": 59,
            "workMode": "ForceCharge", "extraParam": {"fdPwr": 10500.0, "fdSoc": 90.0}
        });
        let receipt = serde_json::from_value(serde_json::json!({"group": group, "verified_index": 2})).unwrap();
        store.update_site("site-1", |events| {
            let state = events.get_mut(&event.code).unwrap();
            state.receipt = Some(receipt);
            state.schedule_decided = true;
            // Match the production 08:00 provisional receipt/read-back timeout.
            state.write_failure = Some(OctopusWriteFailure {
                message: "read-back timed out".into(), first_ms: 0, last_ms: 0, attempts: 1,
            });
        }).unwrap();
        group
    }

    #[tokio::test]
    async fn cancellation_removes_only_cancelled_charge_and_survives_restart() {
        let (path, store) = startup_test_store("cancel");
        let mut policy = octopus_policy();
        policy.auto_join = true;
        policy.dry_run = false;
        let confirmed = happy_hour_fixture("2026-10-25", 7, true);
        let mut cancelled = happy_hour_fixture("2026-10-25", 8, true);
        let confirmed_group = cancellation_fixture(&store, &confirmed);
        // Avoid a due retry for the still-confirmed fixture.
        store.update_site("site-1", |events| events.get_mut(&confirmed.code).unwrap().write_failure = None).unwrap();
        let cancelled_group = cancellation_fixture(&store, &cancelled);
        let owner_group = serde_json::json!({"startHour": 23, "endHour": 23, "workMode": "ForceCharge"});
        let control = CancellationControl {
            groups: Mutex::new(vec![owner_group.clone(), confirmed_group.clone(), cancelled_group]),
            failures_left: Mutex::new(0),
        };
        cancelled.joined = false;
        // Deliberately stale input flag: raw joined is authoritative.
        cancelled.octopus_confirmed = true;
        let source = CancellationSource(Mutex::new(Ok(vec![confirmed.clone(), cancelled.clone()])));
        let cache = Arc::new(RwLock::new(HashMap::new()));
        let now = confirmed.start_ms - 900_000;
        let notifications = NotificationDispatcher::disabled();
        let context = OctopusTickContext::default();
        let outcome = octopus_tick("site-1", &policy, &source, Some(&control), &store, &cache,
            None, &notifications, now, &context).await;
        assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
        assert_eq!(*control.groups.lock().unwrap(), vec![owner_group, confirmed_group]);
        let visible = cache.read().unwrap()["site-1"].clone().unwrap();
        assert!(visible[0].joined && visible[0].octopus_confirmed);
        assert!(!visible[1].joined && !visible[1].octopus_confirmed);
        let persisted = store.site("site-1");
        let state = &persisted[&cancelled.code];
        assert!(state.happy_hour.as_ref().unwrap().cancelled);
        assert!(state.cleanup_terminal && state.receipt.is_none() && state.write_failure.is_none());
        // Historical bookings still count against the conservative weekly cap.
        assert!(booking_codes(&decide_octopus_tick(&[happy_hour_fixture("2026-10-25", 14, false)], &policy, now, &persisted)).is_empty());
        drop(store);
        let store = OctopusStateStore::load(path.clone()).unwrap();
        let again = octopus_tick("site-1", &policy, &source, Some(&control), &store, &cache,
            None, &notifications, now + 900_000, &context).await;
        assert!(again.failures.is_empty(), "{:?}", again.failures);
        assert_eq!(control.groups.lock().unwrap().len(), 2);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn cancellation_cleanup_retries_after_restart_even_if_octopus_is_down() {
        let (path, store) = startup_test_store("cancel-retry");
        let mut policy = octopus_policy();
        policy.dry_run = false;
        let mut event = happy_hour_fixture("2026-10-25", 8, true);
        let group = cancellation_fixture(&store, &event);
        let control = CancellationControl { groups: Mutex::new(vec![group]), failures_left: Mutex::new(1) };
        event.joined = false;
        let source = CancellationSource(Mutex::new(Ok(vec![event.clone()])));
        let cache = Arc::new(RwLock::new(HashMap::new()));
        let notifications = NotificationDispatcher::disabled();
        let context = OctopusTickContext::default();
        let now = event.start_ms - 3_600_000;
        let outcome = octopus_tick("site-1", &policy, &source, Some(&control), &store, &cache,
            None, &notifications, now, &context).await;
        assert!(outcome.failures.iter().any(|failure| failure.contains("temporary FoxESS outage")));
        assert!(store.site("site-1")[&event.code].receipt.is_some());
        drop(store);
        let store = OctopusStateStore::load(path.clone()).unwrap();
        *source.0.lock().unwrap() = Err("Octopus unavailable".into());
        let outcome = octopus_tick("site-1", &policy, &source, Some(&control), &store, &cache,
            None, &notifications, now + 900_000, &context).await;
        assert!(!outcome.fetch_succeeded);
        assert!(control.groups.lock().unwrap().is_empty());
        assert!(store.site("site-1")[&event.code].cleanup_terminal);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn missing_events_and_unconfirmed_new_bookings_are_not_cancellations() {
        let (path, store) = startup_test_store("cancel-evidence");
        let mut event = happy_hour_fixture("2026-10-25", 8, true);
        cancellation_fixture(&store, &event);
        record_happy_hour_cancellations(&store, "site-1", &[]).unwrap();
        assert!(!store.site("site-1")[&event.code].happy_hour.as_ref().unwrap().cancelled);
        event.code = "new-pending".into();
        event.octopus_confirmed = false;
        record_happy_hour_booking(&store, "site-1", &event).unwrap();
        event.joined = false;
        record_happy_hour_cancellations(&store, "site-1", &[event.clone()]).unwrap();
        assert!(!store.site("site-1")[&event.code].happy_hour.as_ref().unwrap().cancelled);
        assert!(decide_octopus_tick(&[], &octopus_policy(), event.start_ms - 900_000, &store.site("site-1")).cleanup.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cancellation_also_removes_legacy_unconfirmed_live_receipts() {
        let (path, store) = startup_test_store("cancel-legacy");
        let mut event = happy_hour_fixture("2026-10-25", 8, true);
        cancellation_fixture(&store, &event);
        // Legacy receipts have no booking confirmation/history metadata.
        store.update_site("site-1", |events| events.get_mut(&event.code).unwrap().happy_hour = None).unwrap();
        event.joined = false;
        record_happy_hour_cancellations(&store, "site-1", &[event.clone()]).unwrap();
        let plan = decide_octopus_tick(&[event.clone()], &octopus_policy(), event.start_ms - 900_000, &store.site("site-1"));
        assert!(plan.cleanup[0].booking_cancelled);
        assert!(plan.cleanup[0].receipt.is_some());
        assert!(!plan.events[0].event.joined && !plan.events[0].schedule);
        assert!(plan.events[0].commitment.is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn cancelled_charge_is_paid_even_when_the_ledger_says_booked() {
        let (path, store) = startup_test_store("cancel-breaker");
        let mut event = happy_hour_fixture("2026-10-25", 8, true);
        let group = cancellation_fixture(&store, &event);
        store.append_ledger("site-1", AutomationLedgerEntry {
            event_code: event.code.clone(), event_local_date: "2026-10-25".into(),
            event_end_ms: event.end_ms, event: Some(event.clone()), booked: true,
            receipt: store.site("site-1")[&event.code].receipt.clone().unwrap(),
        }).unwrap();
        event.joined = false;
        record_happy_hour_cancellations(&store, "site-1", &[event.clone()]).unwrap();
        store.update_money_breaker("site-1", |breaker| {
            breaker.last_meter = Some(MeterSample {
                at_ms: event.start_ms, counter_kwh: Some(0.0), power_kw: None,
            });
        }).unwrap();
        let control = CancellationControl { groups: Mutex::new(vec![group]), failures_left: Mutex::new(0) };
        let failures = money_breaker_tick_with_meter("site-1", &octopus_policy(), &control, &store,
            None, &NotificationDispatcher::disabled(),
            &Telemetry::from_fields([("gridConsumption".into(), 0.30)]), event.start_ms + 60_000).await;
        assert!(failures.is_empty(), "{failures:?}");
        let breaker = store.money_breaker("site-1");
        assert!(breaker.tripped, "cancelled booking must not receive Happy Hour credit");
        assert!((breaker.trip_paid_kwh - 0.30).abs() < 1e-9);
        assert!(control.groups.lock().unwrap().is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn guard_requires_octopus_confirmation_independently_of_booked() {
        let policy = octopus_policy();
        let mut event = happy_hour_fixture("2026-10-25", 7, true);
        event.octopus_confirmed = false;
        let ScheduleIntent::Group(group) = event_to_schedule(&event, &policy).unwrap() else { panic!("group") };
        assert!(guard_automation_write(&group, &event, true, &policy, event.start_ms).is_err());
        event.octopus_confirmed = true;
        assert!(guard_automation_write(&group, &event, true, &policy, event.start_ms).is_ok());
    }

    #[tokio::test]
    async fn forced_charge_requires_a_free_window_even_when_the_planner_requests_a_write() {
        let mut policy = octopus_policy();
        policy.dry_run = false;
        let free = flex_event(
            FlexEventKind::FreeElectricity,
            false,
            FlexCapacityStatus::Available,
            chrono::DateTime::parse_from_rfc3339("2026-11-15T11:00:00Z")
                .unwrap().timestamp_millis(),
            chrono::DateTime::parse_from_rfc3339("2026-11-15T12:00:00Z")
                .unwrap().timestamp_millis(),
        );
        let ScheduleIntent::Group(group) = event_to_schedule(&free, &policy).unwrap() else {
            panic!("free electricity charge group");
        };
        // Bypass the planner and policy mapping deliberately: the last write
        // boundary must still reject paid Power Ups and unconfirmed bookings.
        for (index, (kind, confirmed, allowed)) in [
            (FlexEventKind::FreeElectricity, false, true),
            (FlexEventKind::WeekendHappyHour, true, true),
            (FlexEventKind::WeekendHappyHour, false, false),
            (FlexEventKind::SavingSessionTurnUp, true, false),
            (FlexEventKind::SavingSessionTurnDown, true, false),
        ].into_iter().enumerate() {
            let (path, store) = startup_test_store(&format!("free-charge-{index}"));
            let event = FlexEvent {
                kind,
                joined: true, // Local membership must not substitute for confirmation.
                octopus_confirmed: confirmed,
                ..free.clone()
            };
            let mut plan = OctopusTickPlan {
                events: vec![EventDecision {
                    event: event.clone(),
                    intent: Ok(ScheduleIntent::Group(group.clone())),
                    commitment: None,
                    schedule: true,
                }],
                cleanup: Vec::new(),
            };
            let control = BookingControl::default();
            let failures = run_octopus_actions(
                "site-1", &policy, Some(&control), &EmptyFlexSource, &store,
                None, &NotificationDispatcher::disabled(), event.start_ms,
                &OctopusTickContext::default(), &mut plan,
            ).await;
            assert!(failures.is_empty(), "{kind:?}: {failures:?}");
            assert_eq!(control.writes.lock().unwrap().len(), usize::from(allowed), "{kind:?}");
            assert_eq!(store.ledger("site-1").len(), usize::from(allowed), "{kind:?}");
            if !allowed {
                assert!(store.site("site-1").values().all(|record| record.receipt.is_none()));
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn failed_write_retry_requires_current_fetch_confirmation() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let mut event = happy_hour_fixture("2026-10-25", 7, false);
        event.octopus_confirmed = true; // Incoming historical flag is untrusted.
        let now = event.start_ms - 900_000;
        let prior = BTreeMap::from([(event.code.clone(), DurableOctopusEvent {
            end_ms: event.end_ms, joined: true, schedule_decided: true,
            receipt: Some(expired_receipt()),
            write_failure: Some(OctopusWriteFailure {
                message: "conflict".into(), first_ms: now - 900_000, last_ms: now - 900_000, attempts: 1,
            }), ..DurableOctopusEvent::default()
        })]);
        let waiting = decide_octopus_tick(&[event.clone()], &policy, now, &prior);
        assert!(!waiting.events[0].event.octopus_confirmed);
        assert!(!waiting.events[0].schedule);
        assert_eq!(waiting.events[0].commitment, None);
        event.joined = true;
        assert!(decide_octopus_tick(&[event], &policy, now, &prior).events[0].schedule);
    }

    #[test]
    fn eight_shuffled_hours_book_only_latest_two_and_preserve_output_order() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let events = [14, 9, 12, 8, 13, 7, 10, 11].map(|hour| happy_hour_fixture("2026-10-25", hour, false));
        let plan = decide_octopus_tick(&events, &policy, events[5].start_ms - 3_600_000, &BTreeMap::new());
        assert_eq!(booking_codes(&plan).into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from([events[4].code.clone(), events[0].code.clone()]));
        assert_eq!(plan.events.iter().map(|decision| &decision.event.code).collect::<Vec<_>>(),
            events.iter().map(|event| &event.code).collect::<Vec<_>>());
    }

    #[test]
    fn one_fetched_booking_leaves_one_allowance() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let events = [happy_hour_fixture("2026-10-25", 7, true), happy_hour_fixture("2026-10-25", 8, false),
            happy_hour_fixture("2026-10-25", 9, false), happy_hour_fixture("2026-10-25", 10, false)];
        let plan = decide_octopus_tick(&events, &policy, events[0].start_ms - 3_600_000, &BTreeMap::new());
        assert_eq!(booking_codes(&plan), vec![events[3].code.clone()]);
    }

    #[test]
    fn saturday_bookings_block_sunday_but_not_the_following_weekend() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let events = [happy_hour_fixture("2026-10-24", 7, true), happy_hour_fixture("2026-10-24", 8, true),
            happy_hour_fixture("2026-10-25", 7, false), happy_hour_fixture("2026-10-25", 8, false),
            happy_hour_fixture("2026-10-31", 7, false), happy_hour_fixture("2026-11-01", 7, false),
            happy_hour_fixture("2026-11-01", 8, false)];
        let plan = decide_octopus_tick(&events, &policy, events[2].start_ms - 3_600_000, &BTreeMap::new());
        assert_eq!(booking_codes(&plan), vec![events[5].code.clone(), events[6].code.clone()]);
    }

    #[test]
    fn saturday_and_sunday_candidates_book_sundays_latest_two() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let events = [
            happy_hour_fixture("2026-10-25", 14, false),
            happy_hour_fixture("2026-10-24", 14, false),
            happy_hour_fixture("2026-10-25", 7, false),
            happy_hour_fixture("2026-10-24", 7, false),
            happy_hour_fixture("2026-10-25", 13, false),
            happy_hour_fixture("2026-10-24", 13, false),
        ];
        let plan = decide_octopus_tick(
            &events,
            &policy,
            events[3].start_ms - 3_600_000,
            &BTreeMap::new(),
        );
        assert_eq!(booking_codes(&plan), vec![events[0].code.clone(), events[4].code.clone()]);
    }

    #[test]
    fn standing_refusal_on_latest_books_the_next_latest_two() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let events = [7, 14, 12, 13].map(|hour| happy_hour_fixture("2026-10-25", hour, false));
        let now = events[0].start_ms - 3_600_000;
        let prior = BTreeMap::from([(events[1].code.clone(), DurableOctopusEvent {
            end_ms: events[1].end_ms,
            refusal: Some(refusal("book", 1, now)),
            ..DurableOctopusEvent::default()
        })]);
        let plan = decide_octopus_tick(&events, &policy, now, &prior);
        assert_eq!(booking_codes(&plan), vec![events[2].code.clone(), events[3].code.clone()]);
    }

    #[test]
    fn finished_fetched_and_durable_bookings_do_not_free_allowances() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let events = [happy_hour_fixture("2026-10-25", 7, true), happy_hour_fixture("2026-10-25", 8, false),
            happy_hour_fixture("2026-10-25", 9, false), happy_hour_fixture("2026-10-25", 10, false)];
        let prior = BTreeMap::from([(events[1].code.clone(), DurableOctopusEvent {
            end_ms: events[1].end_ms, joined: true, ..DurableOctopusEvent::default()
        })]);
        let plan = decide_octopus_tick(&events, &policy, events[1].start_ms + 60_000, &prior);
        assert!(booking_codes(&plan).is_empty());
        assert!(!plan.events.iter().any(|decision| decision.event.code == events[0].code));
    }

    #[tokio::test]
    async fn cleaned_bookings_missing_from_listing_survive_restart_until_week_end() {
        let (path, store) = startup_test_store("week-history");
        let mut policy = octopus_policy();
        policy.auto_join = true;
        policy.dry_run = false;
        let saturday = [happy_hour_fixture("2026-10-31", 7, true), happy_hour_fixture("2026-10-31", 8, true)];
        let sunday = [happy_hour_fixture("2026-11-01", 7, false), happy_hour_fixture("2026-11-01", 8, false)];
        let now = sunday[0].start_ms - 3_600_000;
        for event in &saturday {
            // A successful full fetch must remember even finished hours that
            // the planner filters out; a future listing may omit them.
            let source = BookingSource { event: Mutex::new(event.clone()), books: Mutex::new(0) };
            let cache = Arc::new(RwLock::new(HashMap::new()));
            let outcome = octopus_tick("site-1", &policy, &source, Some(&BookingControl::default()), &store, &cache, None,
                &NotificationDispatcher::disabled(), now, &OctopusTickContext::default()).await;
            assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
            store.update_site("site-1", |events| {
                events.get_mut(&event.code).unwrap().receipt = Some(expired_receipt());
            }).unwrap();
        }
        let plan = decide_octopus_tick(&sunday, &policy, now, &store.site("site-1"));
        let failures = run_scheduler_cleanups("site-1", &policy, Some(&BookingControl::default()), &store,
            None, &NotificationDispatcher::disabled(), now, &plan.cleanup).await;
        assert!(failures.is_empty());
        drop(store);
        let store = OctopusStateStore::load(path.clone()).unwrap();
        let prior = store.site("site-1");
        assert_eq!(prior.len(), 2, "cleanup must retain the weekend's spent allowance");
        assert!(prior.values().all(|state| state.cleanup_terminal && state.receipt.is_none()));
        assert!(booking_codes(&decide_octopus_tick(&sunday, &policy, now, &prior)).is_empty());
        let monday = happy_hour_fixture("2026-11-02", 7, false);
        assert!(run_scheduler_cleanups("site-1", &policy, None, &store, None,
            &NotificationDispatcher::disabled(), monday.start_ms, &[]).await.is_empty());
        assert!(store.site("site-1").is_empty(), "old terminal booking history can expire next week");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn zero_cap_never_books() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        policy.max_happy_hours_per_weekend = 0;
        let event = happy_hour_fixture("2026-10-25", 7, false);
        assert!(booking_codes(&decide_octopus_tick(std::slice::from_ref(&event), &policy,
            event.start_ms - 3_600_000, &BTreeMap::new())).is_empty());
    }

    #[test]
    fn standing_refusal_does_not_consume_an_allowance() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        policy.max_happy_hours_per_weekend = 1;
        let events = [happy_hour_fixture("2026-10-25", 7, false), happy_hour_fixture("2026-10-25", 8, false),
            happy_hour_fixture("2026-10-25", 9, false)];
        let now = events[0].start_ms - 3_600_000;
        let prior = BTreeMap::from([(events[2].code.clone(), DurableOctopusEvent {
            end_ms: events[2].end_ms, refusal: Some(refusal("book", 1, now)),
            ..DurableOctopusEvent::default()
        })]);
        let plan = decide_octopus_tick(&events, &policy, now, &prior);
        assert_eq!(booking_codes(&plan), vec![events[1].code.clone()]);
    }

    #[test]
    fn confirmed_happy_hour_schedules_with_auto_join_off_but_local_only_does_not() {
        let policy = octopus_policy();
        let mut event = happy_hour_fixture("2026-10-25", 7, true);
        let now = event.start_ms - 3_600_000;
        let confirmed = decide_octopus_tick(&[event.clone()], &policy, now, &BTreeMap::new());
        assert!(confirmed.events[0].schedule);
        assert_eq!(confirmed.events[0].commitment, None);
        event.joined = false;
        let prior = BTreeMap::from([(event.code.clone(), DurableOctopusEvent {
            end_ms: event.end_ms, joined: true, ..DurableOctopusEvent::default()
        })]);
        assert!(!decide_octopus_tick(&[event], &policy, now, &prior).events[0].schedule);
    }

    #[derive(Clone)]
    struct BookingLogCapture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for BookingLogCapture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn confirmation_logs_once_per_event_across_restart() {
        // Isolate tracing callsite interest from subscribers installed by
        // other tests on parallel threads; the child executes this test only.
        const CHILD: &str = "BESS_BOOKING_LOG_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "app::tests::confirmation_logs_once_per_event_across_restart", "--nocapture"])
                .env(CHILD, "1").output().unwrap();
            assert!(output.status.success(), "{}\n{}",
                String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let logs = Arc::new(Mutex::new(Vec::new()));
        let writer = BookingLogCapture(Arc::clone(&logs));
        let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
            .with_max_level(tracing::Level::INFO).with_writer(move || writer.clone()).finish();
        tracing::subscriber::with_default(subscriber, || {
            let (path, store) = startup_test_store("log-edges");
            let mut event = happy_hour_fixture("2026-10-25", 7, true);
            event.octopus_confirmed = false;
            record_happy_hour_booking(&store, "site-1", &event).unwrap();
            record_happy_hour_booking(&store, "site-1", &event).unwrap();
            drop(store);
            let store = OctopusStateStore::load(path.clone()).unwrap();
            record_happy_hour_booking(&store, "site-1", &event).unwrap();
            event.octopus_confirmed = true;
            record_happy_hour_booking(&store, "site-1", &event).unwrap();
            record_happy_hour_booking(&store, "site-1", &event).unwrap();
            // Losing API confirmation must gate writes again, without a log storm.
            event.octopus_confirmed = false;
            record_happy_hour_booking(&store, "site-1", &event).unwrap();
            std::fs::remove_file(path).unwrap();
        });
        let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        assert_eq!(logs.matches("scheduling withheld pending Octopus confirmation").count(), 1, "{logs}");
        assert_eq!(logs.matches("booking confirmed by Octopus event listing").count(), 1, "{logs}");
    }

    fn refusal(operation: &str, attempts: u64, last_ms: i64) -> OctopusRefusal {
        OctopusRefusal {
            operation: operation.into(),
            code: "OE-1310".into(),
            message: "Insufficient tokens to book Weekend Happy Hour event".into(),
            first_ms: last_ms,
            last_ms,
            attempts,
        }
    }

    #[test]
    fn refusal_backoff_doubles_and_caps_at_eight_hours() {
        let hours = [1, 2, 4, 8, 8];
        for (attempts, expected) in (1_u64..).zip(hours) {
            assert_eq!(
                refusal_backoff(attempts),
                Duration::from_secs(expected * 60 * 60)
            );
        }
    }

    #[test]
    fn write_window_is_only_the_events_local_calendar_day() {
        // Verify that a Happy Hour can be written only on its local event day.
        let event = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 4, 10, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let before = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 3, 22, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let local_midnight =
            chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 3, 23, 0, 0)
                .single()
                .unwrap()
                .timestamp_millis();
        let after = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 5, 0, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        assert!(!write_window_open(event, before, "Europe/London"));
        assert!(write_window_open(event, local_midnight, "Europe/London"));
        assert!(write_window_open(event, event, "Europe/London"));
        assert!(!write_window_open(event, after, "Europe/London"));
        assert!(!write_window_open(event, event, "Mars/Olympus"));
    }

    #[test]
    fn write_window_handles_bst_to_gmt_by_dates_not_hours() {
        // A ±24-hour approximation fails across daylight saving changes.
        let event = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 25, 23, 30, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let same_day = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 25, 0, 30, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        assert!(write_window_open(event, same_day, "Europe/London"));
    }

    #[test]
    fn guard_rejects_an_inclusive_end_at_the_exclusive_event_end() {
        let start_ms = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 1, 2, 11, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let end_ms = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 1, 2, 12, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let event = flex_event(
            FlexEventKind::FreeElectricity,
            false,
            FlexCapacityStatus::Unknown,
            start_ms,
            end_ms,
        );
        let mut group = crate::domain::IntendedScheduleGroup {
            start_hour: 11,
            start_minute: 0,
            end_hour: 12,
            end_minute: 0,
            work_mode: crate::domain::WorkMode::ForceCharge,
            fd_pwr: Some(10_500.0),
            fd_soc: Some(90.0),
            min_soc_on_grid: None,
            max_soc: None,
        };

        assert_eq!(
            guard_automation_write(&group, &event, false, &octopus_policy(), start_ms),
            Err("scheduler group is not wholly inside its event window".into())
        );
        group.end_hour = 11;
        group.end_minute = 59;
        assert_eq!(
            guard_automation_write(&group, &event, false, &octopus_policy(), start_ms),
            Ok(())
        );
    }

    #[test]
    fn cleanup_deadline_belongs_to_event_not_write_day() {
        // Cleanup uses the end of the event’s local day.
        let event_end = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 4, 11, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let expected = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 4, 23, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(
            same_day_cleanup_deadline_for_event(event_end, "Europe/London").unwrap(),
            expected
        );
    }

    #[tokio::test]
    async fn cleanup_deadline_action_path_uses_the_event_day_not_the_write_day() {
        // The planner’s event-day gate normally prevents a write on
        // another day, but a plan assembled by a future caller must still pin
        // cleanup to the event rather than `now_ms`.
        let (path, store) = startup_test_store("event-day-deadline-action-path");
        let mut policy = octopus_policy();
        policy.dry_run = false;
        let event = FlexEvent {
            code: "LATER-DAY".into(),
            name: "later local day".into(),
            start_ms: chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 4, 10, 0, 0)
                .single()
                .unwrap()
                .timestamp_millis(),
            end_ms: chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 4, 11, 0, 0)
                .single()
                .unwrap()
                .timestamp_millis(),
            kind: FlexEventKind::FreeElectricity,
            joined: false,
            provider: "octopus".into(),
            upstream_confirmed: false,
            octopus_confirmed: false,
            capacity_status: FlexCapacityStatus::Available,
            reward_points_per_kwh: None,
        };
        let intent = event_to_schedule(&event, &policy).map_err(|error| error.to_string());
        let mut plan = OctopusTickPlan {
            events: vec![EventDecision {
                event: event.clone(),
                intent,
                commitment: None,
                // Deliberately bypass the planner’s event-day gate to cover this
                // action-path defence in depth.
                schedule: true,
            }],
            cleanup: Vec::new(),
        };
        let write_day = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 1, 12, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let tick_context = OctopusTickContext::with_sim_faults(SimFaultConfig {
            bypass_hardware_guard: true,
            ..SimFaultConfig::default()
        });
        let failures = run_octopus_actions(
            "site-1",
            &policy,
            Some(&AppliedSchedulerControl),
            &EmptyFlexSource,
            &store,
            None,
            &NotificationDispatcher::disabled(),
            write_day,
            &tick_context,
            &mut plan,
        )
        .await;
        assert!(failures.is_empty(), "{failures:?}");
        let persisted = store.site("site-1").remove("LATER-DAY").unwrap();
        let expected = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 4, 23, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(persisted.cleanup_deadline_ms, expected);
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn write_failure_backoff_grows_and_never_retries_past_end() {
        // Retries back off through the event window and stop at its end.
        assert_eq!(write_failure_backoff(1), Duration::from_secs(15 * 60));
        assert_eq!(write_failure_backoff(2), Duration::from_secs(30 * 60));
        assert_eq!(write_failure_backoff(3), Duration::from_secs(60 * 60));
        assert_eq!(write_failure_backoff(9), Duration::from_secs(60 * 60));
        let failure = OctopusWriteFailure {
            message: "conflict".into(),
            first_ms: 0,
            last_ms: 0,
            attempts: 1,
        };
        assert!(!write_failure_allows_attempt(
            Some(&failure),
            14 * 60 * 1_000,
            2_000_000
        ));
        assert!(write_failure_allows_attempt(
            Some(&failure),
            15 * 60 * 1_000,
            2_000_000
        ));
        assert!(!write_failure_allows_attempt(None, 2_000_001, 2_000_000));
    }

    #[test]
    fn live_policy_retries_a_prior_dry_run_decision() {
        // A prior dry-run decision must leave the event eligible for a live write.
        let mut policy = octopus_policy();
        policy.dry_run = false;
        let prior = BTreeMap::from([(
            "EVENT-1".into(),
            DurableOctopusEvent {
                end_ms: 300,
                schedule_decided: true,
                decided_dry_run: true,
                ..DurableOctopusEvent::default()
            },
        )]);
        let plan = decide_octopus_tick(
            &[flex_event(
                FlexEventKind::FreeElectricity,
                false,
                FlexCapacityStatus::Unknown,
                200,
                300,
            )],
            &policy,
            100,
            &prior,
        );
        assert!(plan.events[0].schedule);
    }

    #[test]
    fn legacy_live_fixture_without_dry_run_marker_is_undecided() {
        // The captured legacy state shape has a dry-run
        // decision has neither a receipt nor `decided_dry_run`; serde must not
        // silently reinterpret it as a live write when dry_run is flipped off.
        let fixture: DurableOctopusState = serde_json::from_str(include_str!(
            "../../fixtures/sim/octopus-state-legacy.json"
        ))
        .expect("legacy state fixture must deserialize");
        let mut policy = octopus_policy();
        policy.dry_run = false;
        let event = FlexEvent {
            code: "EVENT_917_041026".into(),
            name: "Weekend Happy Hour".into(),
            start_ms: 1_791_108_000_000,
            end_ms: 1_791_111_600_000,
            kind: FlexEventKind::WeekendHappyHour,
            joined: true,
            provider: "octopus".into(),
            upstream_confirmed: true,
            octopus_confirmed: true,
            capacity_status: FlexCapacityStatus::Available,
            reward_points_per_kwh: None,
        };
        let plan = decide_octopus_tick(
            &[event],
            &policy,
            1_791_100_800_000,
            fixture.sites.get("site-a").expect("site-a state"),
        );
        assert!(
            plan.events[0].schedule,
            "legacy dry-run state must be retried live"
        );
    }

    #[test]
    fn terminal_owner_handoff_cannot_be_replanned_before_event_end() {
        // An owner edit can invalidate the scheduler receipt while
        // the event was still upcoming.  The terminal hand-off must be a hard
        // planner fence, not merely cleanup history.
        let mut policy = octopus_policy();
        policy.dry_run = false;
        let prior = BTreeMap::from([(
            "EVENT-1".into(),
            DurableOctopusEvent {
                end_ms: 300,
                joined: true,
                schedule_decided: true,
                cleanup_terminal: true,
                ..DurableOctopusEvent::default()
            },
        )]);
        let plan = decide_octopus_tick(
            &[flex_event(
                FlexEventKind::FreeElectricity,
                false,
                FlexCapacityStatus::Unknown,
                200,
                300,
            )],
            &policy,
            100,
            &prior,
        );
        assert!(!plan.events[0].schedule);
    }

    #[test]
    fn refusal_inside_its_window_does_not_create_a_commitment() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let prior = BTreeMap::from([(
            "EVENT-1".into(),
            DurableOctopusEvent {
                end_ms: 10_000_000,
                refusal: Some(refusal("book", 1, 1_000)),
                ..DurableOctopusEvent::default()
            },
        )]);
        let event = flex_event(
            FlexEventKind::WeekendHappyHour,
            false,
            FlexCapacityStatus::Available,
            2_000,
            10_000_000,
        );

        let hour_ms = 60 * 60 * 1_000;
        let waiting = decide_octopus_tick(
            std::slice::from_ref(&event),
            &policy,
            1_000 + hour_ms - 1,
            &prior,
        );
        assert_eq!(waiting.events[0].commitment, None);

        let due = decide_octopus_tick(&[event], &policy, 1_000 + hour_ms, &prior);
        assert_eq!(due.events[0].commitment, Some(EventCommitment::Book));
    }

    #[test]
    fn an_event_that_has_started_is_never_joined() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let plan = decide_octopus_tick(
            &[flex_event(
                FlexEventKind::SavingSessionTurnDown,
                false,
                FlexCapacityStatus::Available,
                1_000,
                3_000,
            )],
            &policy,
            1_000,
            &SiteOctopusState::default(),
        );
        assert_eq!(plan.events[0].commitment, None);
    }

    #[test]
    fn refusal_is_a_successful_tick_but_a_transient_failure_is_not() {
        assert!(is_octopus_refusal(&FlexMutationError {
            error_code: Some("OE-1310".into()),
            message: "Insufficient tokens to book Weekend Happy Hour event".into(),
        }));
        assert!(!is_octopus_refusal(&FlexMutationError {
            error_code: None,
            message: "timeout".into(),
        }));
        assert!(octopus_tick_succeeded(true, &[]));
        assert!(!octopus_tick_succeeded(false, &[]));
        assert!(!octopus_tick_succeeded(true, &["timeout".into()]));
    }

    #[test]
    fn a_successful_operation_clears_the_standing_refusal() {
        let mut events = BTreeMap::from([(
            "EVENT-1".into(),
            DurableOctopusEvent {
                refusal: Some(refusal("book", 2, 1_000)),
                ..DurableOctopusEvent::default()
            },
        )]);
        mark_octopus_event_joined(&mut events, "EVENT-1".into(), 10_000, 20_000);
        assert!(events["EVENT-1"].joined);
        assert_eq!(events["EVENT-1"].refusal, None);
    }

    #[test]
    fn already_joined_observation_is_announced_once_per_state_transition() {
        assert!(should_announce_already_joined(true, None));
        assert!(should_announce_already_joined(
            true,
            Some(&DurableOctopusEvent::default())
        ));
        assert!(!should_announce_already_joined(
            true,
            Some(&DurableOctopusEvent {
                joined: true,
                ..DurableOctopusEvent::default()
            })
        ));
        assert!(!should_announce_already_joined(false, None));
    }

    #[test]
    fn foxess_cloud_default_poll_interval_is_sixty_seconds() {
        assert_eq!(
            effective_poll_interval(&foxess_source(None), 1_000),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn foxess_cloud_poll_override_is_floored_and_honored() {
        assert_eq!(
            effective_poll_interval(&foxess_source(Some(5_000)), 1_000),
            Duration::from_secs(60)
        );
        assert_eq!(
            effective_poll_interval(&foxess_source(Some(300_000)), 1_000),
            Duration::from_secs(300)
        );
    }

    #[test]
    fn octopus_poll_override_is_floored_and_honored() {
        let mut policy = octopus_policy();
        policy.poll_ms = None;
        assert_eq!(
            effective_octopus_poll_interval(&policy),
            Duration::from_secs(15 * 60)
        );
        policy.poll_ms = Some(1_000);
        assert_eq!(
            effective_octopus_poll_interval(&policy),
            Duration::from_secs(15 * 60)
        );
        policy.poll_ms = Some(30 * 60 * 1_000);
        assert_eq!(
            effective_octopus_poll_interval(&policy),
            Duration::from_secs(30 * 60)
        );
    }

    #[test]
    fn free_electricity_needs_no_participant_flag_or_account_mutation() {
        let policy = octopus_policy();
        let plan = decide_octopus_tick(
            &[flex_event(
                FlexEventKind::FreeElectricity,
                false,
                FlexCapacityStatus::Unknown,
                200,
                300,
            )],
            &policy,
            100,
            &BTreeMap::new(),
        );

        assert_eq!(plan.events.len(), 1);
        assert_eq!(plan.events[0].commitment, None);
        assert!(plan.events[0].schedule);
        assert!(matches!(
            plan.events[0].intent,
            Ok(ScheduleIntent::Group(_))
        ));
    }

    #[test]
    fn an_already_joined_event_still_schedules_with_auto_join_off() {
        let policy = octopus_policy();
        assert!(!policy.auto_join);
        let plan = decide_octopus_tick(
            &[flex_event(
                FlexEventKind::SavingSessionTurnUp,
                true,
                FlexCapacityStatus::Available,
                200,
                300,
            )],
            &policy,
            100,
            &BTreeMap::new(),
        );

        assert_eq!(plan.events.len(), 1);
        assert_eq!(
            plan.events[0].commitment, None,
            "nothing may be joined on our behalf"
        );
        assert!(
            plan.events[0].schedule,
            "an event the owner is already in must still drive a schedule"
        );
    }

    #[test]
    fn saving_session_joins_but_happy_hour_books() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let events = [
            flex_event(
                FlexEventKind::SavingSessionTurnDown,
                false,
                FlexCapacityStatus::Available,
                200,
                300,
            ),
            FlexEvent {
                code: "HAPPY-1".into(),
                ..flex_event(
                    FlexEventKind::WeekendHappyHour,
                    false,
                    FlexCapacityStatus::Low,
                    200,
                    300,
                )
            },
        ];
        let plan = decide_octopus_tick(&events, &policy, 100, &BTreeMap::new());

        assert_eq!(plan.events[0].commitment, Some(EventCommitment::Join));
        assert_eq!(plan.events[1].commitment, Some(EventCommitment::Book));
        assert!(!plan.events[1].schedule, "booking requires a fresh listing before scheduling");
    }

    #[test]
    fn full_happy_hour_is_neither_booked_nor_scheduled() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let plan = decide_octopus_tick(
            &[flex_event(
                FlexEventKind::WeekendHappyHour,
                false,
                FlexCapacityStatus::Full,
                200,
                300,
            )],
            &policy,
            100,
            &BTreeMap::new(),
        );

        assert_eq!(plan.events.len(), 1, "FULL remains a visible event");
        assert_eq!(plan.events[0].commitment, None);
        assert!(!plan.events[0].schedule);
    }

    #[test]
    fn already_ended_event_is_never_scheduled() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let plan = decide_octopus_tick(
            &[flex_event(
                FlexEventKind::FreeElectricity,
                false,
                FlexCapacityStatus::Unknown,
                50,
                100,
            )],
            &policy,
            100,
            &BTreeMap::new(),
        );

        assert!(plan.events.is_empty());
    }

    #[test]
    fn restart_state_prevents_a_second_join_or_schedule() {
        let mut policy = octopus_policy();
        policy.auto_join = true;
        let prior = BTreeMap::from([(
            "EVENT-1".into(),
            DurableOctopusEvent {
                end_ms: 300,
                cleanup_deadline_ms: 0,
                joined: true,
                schedule_decided: true,
                decided_dry_run: false,
                cleanup_terminal: false,
                // A modern live schedule decision is receipt-bound.  A
                // receipt-less record is legacy dry-run evidence and must be
                // retried after the emergency-stop flip.
                receipt: Some(
                    serde_json::from_value(serde_json::json!({
                        "group": {"workMode": "ForceCharge"}, "verified_index": 0
                    }))
                    .unwrap(),
                ),
                refusal: None,
                write_failure: None,
                happy_hour: None,
            },
        )]);
        let plan = decide_octopus_tick(
            &[flex_event(
                FlexEventKind::SavingSessionTurnUp,
                false,
                FlexCapacityStatus::Available,
                200,
                300,
            )],
            &policy,
            100,
            &prior,
        );

        assert!(plan.events[0].event.joined);
        assert_eq!(plan.events[0].commitment, None);
        assert!(!plan.events[0].schedule);
    }

    #[test]
    fn ended_state_requests_receipt_bound_cleanup() {
        let receipt: SchedulerReceipt = serde_json::from_value(serde_json::json!({
            "group": {"workMode": "ForceCharge"},
            "verified_index": 2
        }))
        .unwrap();
        let prior = BTreeMap::from([(
            "FREE-1".into(),
            DurableOctopusEvent {
                end_ms: 100,
                cleanup_deadline_ms: 200,
                joined: true,
                schedule_decided: true,
                decided_dry_run: false,
                cleanup_terminal: false,
                receipt: Some(receipt.clone()),
                refusal: None,
                write_failure: None,
                happy_hour: None,
            },
        )]);
        let plan = decide_octopus_tick(&[], &octopus_policy(), 100, &prior);

        assert_eq!(plan.cleanup.len(), 1);
        assert_eq!(plan.cleanup[0].event_code, "FREE-1");
        assert_eq!(plan.cleanup[0].receipt, Some(receipt));
        assert!(!plan.cleanup[0].past_deadline);
    }

    #[test]
    fn expired_at_startup_is_purged_within_its_same_day_deadline() {
        let prior = BTreeMap::from([(
            "FREE-1".into(),
            DurableOctopusEvent {
                end_ms: 100,
                cleanup_deadline_ms: 300,
                receipt: Some(
                    serde_json::from_value(serde_json::json!({
                        "group": {"workMode": "ForceCharge"},
                        "verified_index": 0
                    }))
                    .unwrap(),
                ),
                ..DurableOctopusEvent::default()
            },
        )]);
        let plan = decide_octopus_tick(&[], &octopus_policy(), 101, &prior);

        assert_eq!(
            plan.cleanup.len(),
            1,
            "startup runs end-window cleanup first"
        );
        assert!(!plan.cleanup[0].past_deadline);
    }

    #[tokio::test]
    async fn octopus_tick_uses_the_flex_source_and_updates_the_event_cache() {
        let (path, store) = startup_test_store("tick-wire-seam");
        let cache = Arc::new(RwLock::new(HashMap::new()));

        let outcome = octopus_tick(
            "site-1",
            &octopus_policy(),
            &EmptyFlexSource,
            None,
            &store,
            &cache,
            None,
            &NotificationDispatcher::disabled(),
            100,
            &OctopusTickContext::default(),
        )
        .await;

        assert!(outcome.fetch_succeeded);
        assert!(outcome.failures.is_empty());
        assert_eq!(cache.read().unwrap().get("site-1"), Some(&Ok(Vec::new())));
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    struct BreakerSchedulerControl {
        device: WatchdogSchedulerControl,
        outcomes: Mutex<std::collections::VecDeque<Result<SchedulerCleanupResult, &'static str>>>,
        cleanups: Mutex<usize>,
    }

    #[async_trait]
    impl SchedulerControl for BreakerSchedulerControl {
        async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>> {
            self.device.read_scheduler_groups().await
        }

        async fn append_schedule_group_durable(
            &self,
            _: &crate::domain::IntendedScheduleGroup,
            _: bool,
            _: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync),
        ) -> anyhow::Result<SchedulerApplyResult> {
            unreachable!("breaker never appends a group")
        }

        async fn cleanup_schedule_group(
            &self,
            receipt: &SchedulerReceipt,
            dry_run: bool,
        ) -> anyhow::Result<SchedulerCleanupResult> {
            assert!(!dry_run, "emergency cleanup must be live even under dry_run");
            *self.cleanups.lock().unwrap() += 1;
            let outcome = self.outcomes.lock().unwrap().pop_front();
            match outcome {
                Some(outcome) => outcome.map_err(|error| anyhow::anyhow!(error)),
                None => self.device.cleanup_schedule_group(receipt, dry_run).await,
            }
        }

        fn device_sn(&self) -> &str {
            "TEST-BREAKER"
        }
    }

    #[derive(Default)]
    struct BreakerEvidence {
        audits: Mutex<Vec<FlexAuditRecord>>,
        notifications: Mutex<Vec<OwnerNotification>>,
    }

    #[async_trait]
    impl HistoryStore for BreakerEvidence {
        fn record(&self, _: HistPoint) {}
        fn record_alert(&self, _: AlertRecord) {}
        fn record_flex_audit(&self, audit: FlexAuditRecord) {
            self.audits.lock().unwrap().push(audit);
        }
        async fn series(&self, _: crate::ports::SeriesQuery) -> Result<Vec<crate::ports::SeriesPoint>, String> {
            unreachable!()
        }
        async fn stats(
            &self, _: &str, _: Option<&str>, _: &str, _: i64, _: i64,
        ) -> Result<crate::ports::FieldStats, String> {
            unreachable!()
        }
        async fn alert_history(&self, _: Option<&str>, _: i64, _: i64) -> Result<Vec<AlertRecord>, String> {
            unreachable!()
        }
    }

    #[async_trait]
    impl crate::domain::NotificationSink for BreakerEvidence {
        async fn deliver(&self, notification: OwnerNotification) -> Result<(), String> {
            self.notifications.lock().unwrap().push(notification);
            Ok(())
        }
    }

    fn breaker_cleanup_fixture(name: &str) -> (PathBuf, OctopusStateStore, BreakerSchedulerControl) {
        let (path, store) = startup_test_store(name);
        let receipt = expired_receipt();
        store.append_ledger("site-a", AutomationLedgerEntry {
            event_code: "BREAKER-EVENT".into(),
            event_local_date: "2026-10-04".into(),
            event_end_ms: 3_600_000,
            event: None,
            booked: false,
            receipt: receipt.clone(),
        }).unwrap();
        store.update_site("site-a", |events| {
            events.insert("BREAKER-EVENT".into(), DurableOctopusEvent {
                end_ms: 3_600_000,
                receipt: Some(receipt.clone()),
                ..DurableOctopusEvent::default()
            });
        }).unwrap();
        let group = serde_json::to_value(&receipt).unwrap()["group"].clone();
        let control = BreakerSchedulerControl {
            device: WatchdogSchedulerControl {
                groups: Mutex::new(vec![group]),
                reads: Mutex::new(0),
            },
            outcomes: Mutex::new(std::collections::VecDeque::new()),
            cleanups: Mutex::new(0),
        };
        (path, store, control)
    }

    async fn breaker_cleanup_tick(
        store: &OctopusStateStore,
        control: &BreakerSchedulerControl,
        evidence: &BreakerEvidence,
        notifications: &NotificationDispatcher,
        now: i64,
    ) -> Vec<String> {
        money_breaker_tick_with_meter(
            "site-a",
            &octopus_policy(),
            control,
            store,
            Some(evidence),
            notifications,
            &Telemetry::from_fields([("gridConsumption".into(), 0.0)]),
            now,
        )
        .await
    }

    #[tokio::test]
    async fn money_breaker_cleanup_retry_after_trip_failure_succeeds() {
        let (path, store, control) = breaker_cleanup_fixture("breaker-cleanup-trip");
        // Seed paid meter evidence above the unchanged trip threshold.
        store.update_money_breaker("site-a", |breaker| {
            breaker.paid_samples.push(PaidImportSample { at_ms: 0, kwh: 0.30 });
        }).unwrap();
        control.outcomes.lock().unwrap().push_back(Err("41203 timeout"));
        let evidence = Arc::new(BreakerEvidence::default());
        let notifications = NotificationDispatcher::queued(evidence.clone());
        let failures = breaker_cleanup_tick(&store, &control, &evidence, &notifications, 0).await;
        assert_eq!(failures, ["BREAKER-EVENT: breaker cleanup: 41203 timeout"]);
        let breaker = store.money_breaker("site-a");
        assert!(breaker.tripped);
        assert_eq!(breaker.cleanup_failures, 1);
        assert_eq!(breaker.cleanup_retry_after_ms, Some(60_000));
        assert_eq!(control.device.groups.lock().unwrap().len(), 1);
        assert!(!store.site("site-a")["BREAKER-EVENT"].cleanup_terminal);
        assert!(
            breaker_cleanup_tick(&store, &control, &evidence, &notifications, 60_000)
                .await
                .is_empty()
        );
        assert!(control.device.groups.lock().unwrap().is_empty());
        let event = &store.site("site-a")["BREAKER-EVENT"];
        assert!(event.cleanup_terminal && event.schedule_decided && event.receipt.is_none());
        let breaker = store.money_breaker("site-a");
        assert!(breaker.tripped, "cleanup must not re-arm the breaker");
        assert_eq!(breaker.cleanup_failures, 0);
        assert_eq!(breaker.cleanup_retry_after_ms, None);
        assert!(
            breaker_cleanup_tick(&store, &control, &evidence, &notifications, 120_000)
                .await
                .is_empty()
        );
        assert_eq!(*control.cleanups.lock().unwrap(), 2, "done entries must not be retried");
        {
            let audits = evidence.audits.lock().unwrap();
            assert_eq!(audits.iter().filter(|a| a.action == "breaker_trip").count(), 1);
            assert!(audits.iter().any(|a| a.action == "breaker_cleanup_retry" && a.outcome == "removed"));
        }
        tokio::task::yield_now().await;
        assert_eq!(evidence.notifications.lock().unwrap().len(), 2, "trip plus first cleanup failure");
        drop(store);
        let reloaded = OctopusStateStore::load(path.clone()).unwrap().money_breaker("site-a");
        assert_eq!(reloaded.cleanup_failures, 0);
        assert_eq!(reloaded.cleanup_retry_after_ms, None);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn money_breaker_cleanup_retry_waits_for_deadline() {
        let (path, store, control) = breaker_cleanup_fixture("breaker-cleanup-wait");
        store.update_money_breaker("site-a", |breaker| {
            breaker.tripped = true;
            breaker.cleanup_failures = 1;
            breaker.cleanup_retry_after_ms = Some(60_000);
        }).unwrap();
        let evidence = BreakerEvidence::default();
        let notifications = NotificationDispatcher::disabled();
        assert!(
            breaker_cleanup_tick(&store, &control, &evidence, &notifications, 59_999)
                .await
                .is_empty()
        );
        assert_eq!(*control.cleanups.lock().unwrap(), 0);
        assert_eq!(store.money_breaker("site-a").cleanup_retry_after_ms, Some(60_000));
        assert!(evidence.audits.lock().unwrap().is_empty());
        assert!(
            breaker_cleanup_tick(&store, &control, &evidence, &notifications, 60_000)
                .await
                .is_empty()
        );
        assert_eq!(*control.cleanups.lock().unwrap(), 1);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn money_breaker_cleanup_retry_survives_restart() {
        let (path, store, control) = breaker_cleanup_fixture("breaker-cleanup-restart");
        store.update_money_breaker("site-a", |breaker| {
            breaker.paid_samples.push(PaidImportSample { at_ms: 0, kwh: 0.30 });
        }).unwrap();
        control.outcomes.lock().unwrap().push_back(Err("40256 illegal timestamp"));
        let evidence = BreakerEvidence::default();
        let notifications = NotificationDispatcher::disabled();
        assert_eq!(breaker_cleanup_tick(&store, &control, &evidence, &notifications, 0).await.len(), 1);
        drop(store);
        let store = OctopusStateStore::load(path.clone()).unwrap();
        assert!(store.money_breaker("site-a").tripped);
        assert_eq!(store.money_breaker("site-a").cleanup_failures, 1);
        assert_eq!(store.money_breaker("site-a").cleanup_retry_after_ms, Some(60_000));
        assert!(
            breaker_cleanup_tick(&store, &control, &evidence, &notifications, 60_000)
                .await
                .is_empty()
        );
        assert!(control.device.groups.lock().unwrap().is_empty());
        assert!(store.site("site-a")["BREAKER-EVENT"].cleanup_terminal);
        assert_eq!(store.money_breaker("site-a").cleanup_failures, 0);
        assert_eq!(store.money_breaker("site-a").cleanup_retry_after_ms, None);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn money_breaker_cleanup_retry_requires_trip() {
        let (path, store, control) = breaker_cleanup_fixture("breaker-cleanup-armed");
        let evidence = BreakerEvidence::default();
        assert!(
            breaker_cleanup_tick(&store, &control, &evidence, &NotificationDispatcher::disabled(), 60_000)
                .await
                .is_empty()
        );
        assert!(!store.money_breaker("site-a").tripped);
        assert_eq!(*control.cleanups.lock().unwrap(), 0);
        assert!(store.site("site-a")["BREAKER-EVENT"].receipt.is_some());
        assert!(evidence.audits.lock().unwrap().is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn money_breaker_cleanup_retry_backoff_caps_and_notifies_once() {
        let (path, store, control) = breaker_cleanup_fixture("breaker-cleanup-cap");
        // Old persisted states have no retry fields; their first retry is immediate.
        let legacy: MoneyBreakerState = serde_json::from_str(r#"{"tripped":true}"#).unwrap();
        store.update_money_breaker("site-a", |breaker| *breaker = legacy).unwrap();
        let evidence = Arc::new(BreakerEvidence::default());
        let notifications = NotificationDispatcher::queued(evidence.clone());
        let mut now = 0;
        for (i, minutes) in [1, 2, 4, 8, 15, 15].into_iter().enumerate() {
            control.outcomes.lock().unwrap().push_back(if i % 2 == 0 {
                Err("41203 timeout")
            } else {
                Ok(SchedulerCleanupResult::Ambiguous)
            });
            assert_eq!(breaker_cleanup_tick(&store, &control, &evidence, &notifications, now).await.len(), 1);
            let breaker = store.money_breaker("site-a");
            assert_eq!(breaker.cleanup_failures, i as u32 + 1);
            now += minutes * 60_000;
            assert_eq!(breaker.cleanup_retry_after_ms, Some(now));
        }
        tokio::task::yield_now().await;
        assert_eq!(evidence.notifications.lock().unwrap().len(), 1);
        assert_eq!(evidence.audits.lock().unwrap().iter().filter(|a| {
            a.action == "breaker_cleanup_retry" && a.outcome == "failed"
        }).count(), 6);
        // A device group removed by another actor is terminal too.
        control.device.groups.lock().unwrap().clear();
        assert!(
            breaker_cleanup_tick(&store, &control, &evidence, &notifications, now)
                .await
                .is_empty()
        );
        assert_eq!(*control.cleanups.lock().unwrap(), 7);
        assert!(store.site("site-a")["BREAKER-EVENT"].cleanup_terminal);
        assert_eq!(store.money_breaker("site-a").cleanup_failures, 0);
        assert_eq!(store.money_breaker("site-a").cleanup_retry_after_ms, None);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn money_breaker_trip_survives_restart_and_only_reset_rearms() {
        let (path, store) = startup_test_store("money-breaker-restart");
        store
            .update_money_breaker("site-a", |breaker| {
                breaker.tripped = true;
                breaker.tripped_at_ms = Some(123);
                breaker.cleanup_failures = 3;
                breaker.cleanup_retry_after_ms = Some(240_123);
                breaker.reason = Some("paid import limit exceeded".into());
                breaker.paid_kwh = 0.30;
                breaker.paid_cost_gbp = 0.08952;
                breaker.trip_paid_kwh = 0.30;
                breaker.trip_paid_cost_gbp = 0.08952;
            })
            .unwrap();
        drop(store);
        let store = OctopusStateStore::load(path.clone()).unwrap();
        let persisted = store.money_breaker_status("site-a");
        assert!(persisted.tripped);
        assert_eq!(persisted.paid_kwh, 0.30);
        assert_eq!(persisted.paid_cost_gbp, 0.08952);
        let reset = store.reset_money_breaker("site-a").unwrap();
        assert!(!reset.tripped);
        assert!(reset.reason.is_none());
        assert_eq!(reset.cleanup_failures, 0);
        assert_eq!(reset.cleanup_retry_after_ms, None);
        assert_eq!(reset.paid_kwh, 0.0);
        assert_eq!(reset.paid_cost_gbp, 0.0);
        // Reset re-arms only the breaker. The receipt-bound emergency cleanup
        // remains a terminal hand-off for this event, so a same-day poll
        // cannot recreate the group; a distinct legitimate event can plan.
        let start = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 4, 10, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let end = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 10, 4, 11, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let mut stopped = flex_event(
            FlexEventKind::FreeElectricity,
            false,
            FlexCapacityStatus::Available,
            start,
            end,
        );
        stopped.code = "TRIPPED-EVENT".into();
        store
            .update_site("site-a", |events| {
                events.insert(
                    stopped.code.clone(),
                    DurableOctopusEvent {
                        end_ms: end,
                        cleanup_deadline_ms: end,
                        schedule_decided: true,
                        cleanup_terminal: true,
                        ..DurableOctopusEvent::default()
                    },
                );
            })
            .unwrap();
        let now = start - 60 * 60 * 1_000;
        let plan = decide_octopus_tick(
            &[stopped.clone()],
            &octopus_policy(),
            now,
            &store.site("site-a"),
        );
        assert!(
            !plan.events[0].schedule,
            "reset must not recreate the tripped event group"
        );
        let mut next = stopped;
        next.code = "NEXT-LEGITIMATE-EVENT".into();
        let next_plan = decide_octopus_tick(&[next], &octopus_policy(), now, &store.site("site-a"));
        assert!(
            next_plan.events[0].schedule,
            "a later legitimate event remains eligible"
        );
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn third_party_wipe_warns_once_and_reappearance_rearms_it() {
        let (path, store) = startup_test_store("third-party-wipe");
        let owner = serde_json::json!({
            "workMode": "ForceCharge", "startHour": 0, "startMinute": 0,
            "endHour": 5, "endMinute": 29
        });
        let control = ObservationSchedulerControl {
            observations: Mutex::new(std::collections::VecDeque::from([
                vec![owner.clone()], // establish baseline
                vec![],              // vanished: warn
                vec![],              // still missing: no warning storm
                vec![owner.clone()], // restored: re-arm
                vec![],              // a later wipe is a new edge
            ])),
        };
        for now in 1..=5 {
            observe_third_party_scheduler_wipe(
                "site-1",
                Some(&control),
                &store,
                None,
                &NotificationDispatcher::disabled(),
                now,
            )
            .await;
        }
        assert_eq!(
            store.scheduler_warnings("site-1"),
            vec![scheduler_group_label(&owner)]
        );
        // The second warning is current after reappearance then disappearance;
        // the three middle polls have not accumulated duplicate state.
        let state = store.state.lock().unwrap();
        assert_eq!(
            state.scheduler_observations["site-1"].missing_foreign_groups,
            vec![owner]
        );
        drop(state);
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn startup_purge_reports_an_expired_receipt_without_a_control_connection() {
        let (path, store) = startup_test_store("expired-startup-purge");
        store
            .update_site("site-1", |events| {
                events.insert(
                    "FREE-EXPIRED".into(),
                    DurableOctopusEvent {
                        end_ms: 100,
                        cleanup_deadline_ms: 300,
                        receipt: Some(expired_receipt()),
                        ..DurableOctopusEvent::default()
                    },
                );
            })
            .unwrap();

        let failures = purge_expired_receipts_at_startup(
            "site-1",
            &octopus_policy(),
            None,
            &store,
            None,
            &NotificationDispatcher::disabled(),
            101,
        )
        .await;

        assert!(
            failures
                .iter()
                .any(|failure| failure.contains("FREE-EXPIRED"))
        );
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn startup_purge_skips_a_receipt_whose_window_has_not_ended() {
        let (path, store) = startup_test_store("unexpired-startup-purge");
        store
            .update_site("site-1", |events| {
                events.insert(
                    "FREE-FUTURE".into(),
                    DurableOctopusEvent {
                        end_ms: 200,
                        cleanup_deadline_ms: 300,
                        receipt: Some(expired_receipt()),
                        ..DurableOctopusEvent::default()
                    },
                );
            })
            .unwrap();

        let failures = purge_expired_receipts_at_startup(
            "site-1",
            &octopus_policy(),
            None,
            &store,
            None,
            &NotificationDispatcher::disabled(),
            100,
        )
        .await;

        assert!(failures.is_empty());
        drop(store);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn spawned_octopus_poll_runs_startup_purge_before_its_first_fetch() {
        let (path, store) = startup_test_store("spawned-startup-purge");
        store
            .update_site("site-1", |events| {
                events.insert(
                    "FREE-SPAWNED".into(),
                    DurableOctopusEvent {
                        end_ms: 0,
                        cleanup_deadline_ms: 0,
                        receipt: Some(expired_receipt()),
                        ..DurableOctopusEvent::default()
                    },
                );
            })
            .unwrap();
        let startup_result = Arc::new(Mutex::new(None));
        let unit = OctopusUnit {
            site: "site-1".into(),
            provider_kind: "octopus".into(),
            policy: octopus_policy().policy,
            octopus_config: Some(octopus_policy()),
            poll: Duration::from_secs(15 * 60),
            control: None,
            sig: "test".into(),
            startup_result: Some(Arc::clone(&startup_result)),
        };
        let handle = spawn_octopus_poll(
            &unit,
            Arc::new(test_octopus_client()),
            Arc::new(store),
            Arc::new(RwLock::new(HashMap::new())),
            None,
            NotificationDispatcher::disabled(),
        );

        handle.await.unwrap();
        let failures = startup_result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .expect("test hook receives the pre-fetch startup result");
        assert!(
            failures
                .iter()
                .any(|failure| failure.contains("FREE-SPAWNED"))
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn past_same_day_deadline_marks_cleanup_for_an_alert() {
        let state = DurableOctopusEvent {
            end_ms: 100,
            cleanup_deadline_ms: 200,
            receipt: Some(
                serde_json::from_value(serde_json::json!({
                    "group": {"workMode": "ForceCharge"},
                    "verified_index": 0
                }))
                .unwrap(),
            ),
            ..DurableOctopusEvent::default()
        };

        assert!(
            cleanup_decision("FREE-1", &state, 199).is_some_and(|decision| !decision.past_deadline)
        );
        assert!(
            cleanup_decision("FREE-1", &state, 200).is_some_and(|decision| decision.past_deadline)
        );
    }

    #[test]
    fn cleanup_deadline_is_next_inverter_local_midnight() {
        let written = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 6, 1, 22, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let deadline = same_day_cleanup_deadline_for_event(written, "Europe/London").unwrap();
        let expected = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 6, 1, 23, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(deadline, expected);
    }

    #[test]
    fn durable_octopus_state_reloads_join_and_scheduler_receipt() {
        let path =
            std::env::temp_dir().join(format!("bess-octopus-state-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let receipt: SchedulerReceipt = serde_json::from_value(serde_json::json!({
            "group": {"workMode": "ForceCharge", "extraParam": {"unknown": 7}},
            "verified_index": 1
        }))
        .unwrap();
        let store = OctopusStateStore::load(path.clone()).unwrap();
        store
            .update_site("site-1", |events| {
                events.insert(
                    "FREE-1".into(),
                    DurableOctopusEvent {
                        end_ms: 300,
                        cleanup_deadline_ms: 400,
                        joined: true,
                        schedule_decided: true,
                        decided_dry_run: false,
                        cleanup_terminal: false,
                        receipt: Some(receipt.clone()),
                        refusal: Some(refusal("book", 2, 123)),
                        write_failure: None,
                happy_hour: None,
                    },
                );
            })
            .unwrap();
        drop(store);

        let reloaded = OctopusStateStore::load(path.clone()).unwrap();
        let event = reloaded.site("site-1").remove("FREE-1").unwrap();
        assert!(event.joined);
        assert_eq!(event.receipt, Some(receipt));
        assert_eq!(event.refusal, Some(refusal("book", 2, 123)));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn local_sources_use_global_poll_interval() {
        let global_poll_ms = 1_234;
        let expected = Duration::from_millis(global_poll_ms);
        assert_eq!(
            effective_poll_interval(&modbus_source(), global_poll_ms),
            expected
        );
        assert_eq!(
            effective_poll_interval(&mqtt_source(), global_poll_ms),
            expected
        );
    }

    #[test]
    fn retry_backoff_doubles_caps_and_resets_on_success() {
        let base = Duration::from_secs(60);
        let expected = [60, 120, 240, 480, 900, 900];
        let mut backoff = None;
        for seconds in expected {
            let (delay, next_backoff) = next_poll_delay(base, backoff, false);
            assert_eq!(delay, Duration::from_secs(seconds));
            backoff = next_backoff;
        }

        let (delay, next_backoff) = next_poll_delay(base, backoff, true);
        assert_eq!(delay, base);
        assert_eq!(next_backoff, None);

        let (delay, next_backoff) = next_poll_delay(base, next_backoff, false);
        assert_eq!(delay, base);
        assert_eq!(next_backoff, Some(base));
    }

    #[test]
    fn persistent_poll_failures_remain_visible_without_warning_every_retry() {
        let just_before_interval = FAILURE_WARNING_INTERVAL.saturating_sub(Duration::from_secs(1));

        assert!(!should_warn_for_poll_failure(
            0,
            FAILURE_WARNING_INTERVAL,
            Some(FAILURE_WARNING_INTERVAL),
            true,
        ));
        assert!(should_warn_for_poll_failure(
            1,
            Duration::ZERO,
            Some(Duration::ZERO),
            true,
        ));
        assert!(!should_warn_for_poll_failure(
            6,
            FAILURE_WARNING_INTERVAL,
            Some(just_before_interval),
            false,
        ));
        assert!(should_warn_for_poll_failure(
            6,
            FAILURE_WARNING_INTERVAL,
            Some(FAILURE_WARNING_INTERVAL),
            false,
        ));
        assert!(!should_warn_for_poll_failure(
            7,
            FAILURE_WARNING_INTERVAL.saturating_add(Duration::from_secs(1)),
            Some(Duration::from_secs(1)),
            false,
        ));
    }

    #[test]
    fn unit_signature_includes_effective_poll_interval() {
        let source = modbus_source();
        let models = BTreeMap::new();
        let thresholds = AlertThresholds::default();
        let fast = Unit::new("site", "inv", None, &source, &models, 1_000, &thresholds);
        let slow = Unit::new("site", "inv", None, &source, &models, 2_000, &thresholds);
        assert_ne!(fast.sig, slow.sig);
    }

    #[test]
    fn alert_edges_emit_one_raise_and_one_clear_across_hold() {
        let code = AlertCode::CellOverVoltage;
        let evaluated = BTreeSet::from([code]);
        let mut previous = BTreeSet::new();

        let raise = detect_alert_edges(
            &mut previous,
            AlertEvaluation {
                active: BTreeSet::from([code]),
                evaluated: evaluated.clone(),
            },
        );
        let hold = detect_alert_edges(
            &mut previous,
            AlertEvaluation {
                active: BTreeSet::from([code]),
                evaluated: evaluated.clone(),
            },
        );
        let clear = detect_alert_edges(
            &mut previous,
            AlertEvaluation {
                active: BTreeSet::new(),
                evaluated,
            },
        );

        assert_eq!(raise, vec![(code, true)]);
        assert!(hold.is_empty());
        assert_eq!(clear, vec![(code, false)]);
    }

    #[test]
    fn absent_input_does_not_clear_an_active_alert() {
        let code = AlertCode::CellOverVoltage;
        let mut previous = BTreeSet::from([code]);
        let transitions = detect_alert_edges(
            &mut previous,
            AlertEvaluation {
                active: BTreeSet::new(),
                evaluated: BTreeSet::from([AlertCode::Offline, AlertCode::StaleData]),
            },
        );

        assert!(transitions.is_empty());
        assert!(previous.contains(&code));
    }

    /// End-to-end check that the supervisor poll loop writes to InfluxDB.
    /// Ignored by default (needs influxd on
    /// 127.0.0.1:8086); run with `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn supervisor_poll_loop_writes_a_point_to_influx() {
        use crate::adapters::influx::InfluxStore;
        use crate::domain::SiteMeta;
        use crate::ports::{HistoryStore, ServerCfg};

        const BASE: &str = "http://127.0.0.1:8086";
        const DB: &str = "bess_supervisor_it";
        let http = reqwest::Client::new();
        let query = |sql: String| {
            http.post(format!("{BASE}/query"))
                .query(&[("q", sql)])
                .send()
        };
        query(format!("DROP DATABASE {DB}"))
            .await
            .expect("influxd reachable");
        query(format!("CREATE DATABASE {DB}"))
            .await
            .expect("create db");

        // Port 1 is never listening, so every read fails fast and the loop
        // publishes an offline snapshot — which must still be recorded.
        let cfg = AppConfig {
            auth: None,
            tailnet: None,
            cf_access: None,
            server: ServerCfg {
                ws_addr: "127.0.0.1:0".into(),
                poll_ms: 200, ui_dir: None,
            },
            history: None,
            alerts: None,
            notify: None,
            narrative: None,
            sites: vec![Site {
                id: "it-site".into(),
                name: "IT Site".into(),
                meta: SiteMeta::default(),
                alert_rules: vec![],
                vpp: None,
                octopus: None, energy_provider: None, tariff: None,
                peripherals: vec![],
                inverters: vec![Inverter {
                    id: "it-inv".into(),
                    name: "IT Inverter".into(),
                    manufacturer: "test".into(),
                    model: "test".into(),
                    source: Some(DataSource::ModbusTcp {
                        host: "127.0.0.1".into(),
                        port: 1,
                        unit: 1,
                        map: "test".into(),
                    }),
                    batteries: vec![],
                }],
            }],
            orphans: vec![],
            models: BTreeMap::from([("test".into(), ModelMap::default())]),
        };

        let cfg = Arc::new(RwLock::new(cfg));
        let api = WsApi::new(cfg.clone());
        let store: Arc<dyn ConfigStore> = Arc::new(crate::adapters::toml_config::TomlConfig {
            path: std::env::temp_dir().join("supervisor-it-unused.toml"),
        });
        let history: Arc<dyn HistoryStore> = Arc::new(InfluxStore::new(BASE, DB, "production"));
        let supervisor = Arc::new(Supervisor::new(
            cfg,
            api,
            store,
            Some(history),
            NotificationDispatcher::disabled(),
            InstanceMode::production(),
        ));
        supervisor.reconcile();

        // Poll at 200 ms, writer flushes on an 800 ms tick — allow several.
        tokio::time::sleep(Duration::from_millis(3_000)).await;

        let body = http
            .get(format!("{BASE}/query"))
            .query(&[
                ("db", DB),
                (
                    "q",
                    "SELECT count(\"online\") FROM telemetry WHERE site='it-site'",
                ),
                ("epoch", "ms"),
            ])
            .send()
            .await
            .expect("count query")
            .text()
            .await
            .expect("count body");

        assert!(
            body.contains("\"values\""),
            "supervisor wrote no telemetry point: {body}"
        );
        query(format!("DROP DATABASE {DB}")).await.expect("drop db");
    }
}


