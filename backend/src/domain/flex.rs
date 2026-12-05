use chrono::{Datelike, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlexEventKind {
    FreeElectricity,
    SavingSessionTurnDown,
    SavingSessionTurnUp,
    WeekendHappyHour,
    ImportIncentive,
    ExportIncentive,
    DemandTurnDown,
    DemandTurnUp,
}

/// Shared classification used at both automation admission boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexSafetyClass {
    ImportIncentive,
    ExportIncentive,
    DemandTurnDown,
    DemandTurnUp,
}

/// An event-specific override of the provider's participation requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexParticipation {
    Open,
    Join,
    CapacityBooking,
    ProviderDefault,
}

impl FlexEventKind {
    pub fn safety_class(&self) -> FlexSafetyClass {
        match self {
            Self::FreeElectricity | Self::WeekendHappyHour | Self::ImportIncentive =>
                FlexSafetyClass::ImportIncentive,
            Self::SavingSessionTurnDown | Self::DemandTurnDown => FlexSafetyClass::DemandTurnDown,
            Self::SavingSessionTurnUp | Self::DemandTurnUp => FlexSafetyClass::DemandTurnUp,
            Self::ExportIncentive => FlexSafetyClass::ExportIncentive,
        }
    }

    pub fn participation(&self) -> FlexParticipation {
        match self {
            Self::FreeElectricity => FlexParticipation::Open,
            Self::SavingSessionTurnDown | Self::SavingSessionTurnUp => FlexParticipation::Join,
            Self::WeekendHappyHour => FlexParticipation::CapacityBooking,
            _ => FlexParticipation::ProviderDefault,
        }
    }
}

/// Octopus's documented Weekend Happy Hour import-credit allowance. This is
/// an account rule, rather than an inverter setting, so it is shared by the
/// live money breaker and the simulator's invoice calculation.
pub const HAPPY_HOUR_CREDIT_CAP_KWH: f64 = 16.0;

/// Owner-facing projection of the independently persisted money breaker.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MoneyBreakerStatus {
    pub armed: bool,
    pub tripped: bool,
    pub reason: Option<String>,
    pub tripped_at_ms: Option<i64>,
    pub paid_kwh: f64,
    pub paid_cost_gbp: f64,
    /// `grid_consumption` is preferred; `grid_consumption_power` is a
    /// documented integration fallback when the counter is unavailable.
    pub meter_source: Option<String>,
}

/// The one rule for deciding how much import is credited by an Octopus event.
/// `already_credited_kwh` is scoped to the event, making the Happy Hour cap a
/// cap on the complete meter total rather than a cap per poll.
pub fn credited_import_kwh(
    event: &FlexEvent,
    booked: bool,
    time_ms: i64,
    import_kwh: f64,
    already_credited_kwh: f64,
    timezone: &str,
) -> f64 {
    let Ok(timezone) = Tz::from_str(timezone) else {
        return 0.0;
    };
    let local_date = |millis| {
        Utc.timestamp_millis_opt(millis)
            .single()
            .map(|time| time.with_timezone(&timezone).date_naive())
    };
    if event.provider != "octopus" || !import_kwh.is_finite()
        || import_kwh <= 0.0
        // Octopus event end timestamps are exclusive.  In particular, an
        // import sampled at 12:00 belongs to neither a 11:00–12:00 credit
        // window nor its allowance, even if an old FoxESS group is still on.
        || !(event.start_ms..event.end_ms).contains(&time_ms)
        || local_date(time_ms) != local_date(event.start_ms)
    {
        return 0.0;
    }
    match (event.kind.safety_class(), event.kind.participation()) {
        (FlexSafetyClass::ImportIncentive, FlexParticipation::Open) => import_kwh,
        (FlexSafetyClass::ImportIncentive, FlexParticipation::CapacityBooking) if booked => {
            import_kwh.min((HAPPY_HOUR_CREDIT_CAP_KWH - already_credited_kwh).max(0.0))
        }
        _ => 0.0,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlexCapacityStatus {
    Available,
    Low,
    Full,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlexEvent {
    pub code: String,
    pub name: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub kind: FlexEventKind,
    #[serde(default = "default_event_provider")]
    pub provider: String,
    /// Evidence supplied by the provider's latest successful event fetch.
    #[serde(default)]
    pub upstream_confirmed: bool,
    /// For Saving Sessions this also represents an existing Happy Hour booking.
    /// Free Electricity's upstream participant flag is not reliable and is not
    /// used as an eligibility gate.
    pub joined: bool,
    /// Raw membership from the latest successful Octopus event fetch only.
    /// Local state and successful mutations must never set this flag.
    #[serde(default)]
    pub octopus_confirmed: bool,
    #[serde(default)]
    pub capacity_status: FlexCapacityStatus,
    pub reward_points_per_kwh: Option<i64>,
}

pub fn default_event_provider() -> String {
    "octopus".into()
}

impl FlexEvent {
    /// Retain the legacy semantics for Octopus events loaded from old state.
    pub fn confirmed_upstream(&self) -> bool {
        if self.provider != "octopus" {
            return self.upstream_confirmed;
        }
        match self.kind.participation() {
            FlexParticipation::Open => true,
            FlexParticipation::CapacityBooking => self.octopus_confirmed,
            _ => self.upstream_confirmed,
        }
    }

    /// Call before merging a fresh observation with any durable local join.
    pub fn refresh_confirmation(&mut self) {
        if self.provider == "octopus" && self.kind.participation() != FlexParticipation::ProviderDefault {
            self.octopus_confirmed = self.joined;
            self.upstream_confirmed = match self.kind.participation() {
                FlexParticipation::Open => true,
                _ => self.joined,
            };
        }
    }

    pub fn state_key(&self) -> std::borrow::Cow<'_, str> {
        if self.provider == "octopus" {
            self.code.as_str().into()
        } else {
            format!("{}:{}", self.provider, self.code).into()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlexAction {
    NoAction,
    SelfUse,
    Feedin,
    Backup,
    ForceCharge,
    ForceDischarge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlexActionMap {
    #[serde(default = "default_charge_action")]
    pub free_electricity: FlexAction,
    #[serde(default = "default_no_action")]
    pub saving_session_turn_down: FlexAction,
    #[serde(default = "default_charge_action")]
    pub saving_session_turn_up: FlexAction,
    #[serde(default = "default_charge_action")]
    pub weekend_happy_hour: FlexAction,
    #[serde(default = "default_charge_action")]
    pub import_incentive: FlexAction,
    #[serde(default = "default_no_action")]
    pub export_incentive: FlexAction,
    #[serde(default = "default_no_action")]
    pub demand_turn_down: FlexAction,
    #[serde(default = "default_no_action")]
    pub demand_turn_up: FlexAction,
}

impl Default for FlexActionMap {
    fn default() -> Self {
        Self {
            free_electricity: default_charge_action(),
            saving_session_turn_down: default_no_action(),
            saving_session_turn_up: default_charge_action(),
            weekend_happy_hour: default_charge_action(),
            import_incentive: default_charge_action(),
            export_incentive: default_no_action(),
            demand_turn_down: default_no_action(),
            demand_turn_up: default_no_action(),
        }
    }
}

impl FlexActionMap {
    pub fn for_kind(&self, kind: FlexEventKind) -> FlexAction {
        match kind {
            FlexEventKind::FreeElectricity => self.free_electricity,
            FlexEventKind::SavingSessionTurnDown => self.saving_session_turn_down,
            FlexEventKind::SavingSessionTurnUp => self.saving_session_turn_up,
            FlexEventKind::WeekendHappyHour => self.weekend_happy_hour,
            FlexEventKind::ImportIncentive => self.import_incentive,
            FlexEventKind::ExportIncentive => self.export_incentive,
            FlexEventKind::DemandTurnDown => self.demand_turn_down,
            FlexEventKind::DemandTurnUp => self.demand_turn_up,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OctopusSiteCfg {
    /// Environment reference, for example `${OCTOPUS_API_KEY}`. Per-site: each
    /// site authenticates as its own Octopus account, so distinct sites may use
    /// distinct logins (e.g. `${OCTOPUS_API_SITE_A}`).
    pub api_key: String,
    /// Literal or `${VAR}` reference; resolved privately by the Octopus client.
    pub account_number: String,
    /// MPAN literal or `${VAR}` reference; config load/save preserves the reference.
    pub supply_point: String,
    #[serde(default)]
    pub include_dev_events: bool,
    #[serde(default = "free_electricity_campaign_slug_default")]
    pub free_electricity_campaign_slug: String,
    #[serde(default = "free_electricity_events_operation_default")]
    pub free_electricity_events_operation: String,
    #[serde(default = "saving_sessions_operation_default")]
    pub saving_sessions_operation: String,
    #[serde(default = "join_saving_sessions_event_operation_default")]
    pub join_saving_sessions_event_operation: String,
    #[serde(default = "book_saving_sessions_weekend_happy_hour_event_operation_default")]
    pub book_saving_sessions_weekend_happy_hour_event_operation: String,
    #[serde(default = "max_happy_hours_per_weekend_default")]
    pub max_happy_hours_per_weekend: u32,
    #[serde(flatten)]
    pub policy: FlexPolicy,
    /// Preserve the configured table syntax when saving Octopus settings.
    #[serde(skip)]
    pub declared_as_provider: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlexPolicy {
    /// Polling defaults to 15 minutes and can only be made slower.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_ms: Option<u64>,
    /// Durable per-site join/booking/scheduler receipts. Relative paths are resolved
    /// against the dashboard data directory. Sites sharing a `state_path`
    /// share a single store instance (it is keyed internally per site).
    #[serde(default = "octopus_state_path_default")]
    pub state_path: String,
    #[serde(default)]
    pub auto_join: bool,
    #[serde(default = "dry_run_default")]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charge_power_w: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discharge_power_w: Option<f64>,
    #[serde(default = "free_import_cap_kwh_default")]
    pub free_import_cap_kwh: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_soc_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discharge_floor_soc_pct: Option<f64>,
    #[serde(default = "timezone_default")]
    pub timezone: String,
    #[serde(default)]
    pub actions: FlexActionMap,
}

impl std::ops::Deref for OctopusSiteCfg {
    type Target = FlexPolicy;

    fn deref(&self) -> &FlexPolicy {
        &self.policy
    }
}

impl std::ops::DerefMut for OctopusSiteCfg {
    fn deref_mut(&mut self) -> &mut FlexPolicy {
        &mut self.policy
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergyProviderConfig {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(flatten)]
    pub policy: FlexPolicy,
    #[serde(flatten)]
    pub settings: toml::Table,
}

/// Advisory only: booking and validation semantics are deliberately unchanged.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PolicyWarnings {
    pub warnings: Vec<String>,
    pub notices: Vec<String>,
}

pub fn policy_warnings(policy: &FlexPolicy) -> PolicyWarnings {
    let mut warnings = Vec::new();
    let mut notices = Vec::new();
    if policy.auto_join {
        if policy.actions.weekend_happy_hour == FlexAction::NoAction {
            warnings.push("Auto-join books Weekend Happy Hours, but the Happy Hour action is 'no action': no inverter charge will be scheduled.".into());
        }
        for (label, action) in [
            ("turn-down", policy.actions.saving_session_turn_down),
            ("turn-up", policy.actions.saving_session_turn_up),
        ] {
            if action == FlexAction::NoAction {
                notices.push(format!("Auto-join joins {label} Saving Sessions, but the {label} action is 'no action': no inverter change will be scheduled."));
            }
        }
    }
    // House-load-only participation is valid, but it must not imply charging.
    if policy.actions.free_electricity == FlexAction::NoAction {
        notices.push("Free Electricity sessions need no join, but the Free Electricity action is 'no action': no inverter charge will be scheduled.".into());
    }
    let actions = [
        policy.actions.free_electricity,
        policy.actions.weekend_happy_hour,
        policy.actions.saving_session_turn_down,
        policy.actions.saving_session_turn_up,
    ];
    if actions.contains(&FlexAction::ForceCharge) {
        if policy.charge_power_w.is_none() {
            warnings.push("A force-charge action is configured without charge_power_w: the schedule leaves charge power unspecified; charging power depends on inverter settings.".into());
        }
        if policy.target_soc_pct.is_none() {
            warnings.push("A force-charge action is configured without target_soc_pct: the schedule leaves target SoC unspecified; the charge limit depends on inverter settings.".into());
        }
    }
    if actions.contains(&FlexAction::ForceDischarge) {
        if policy.discharge_power_w.is_none() {
            warnings.push("A force-discharge action is configured without discharge_power_w: no discharge schedule can be produced.".into());
        }
        if policy.discharge_floor_soc_pct.is_none() {
            warnings.push("A force-discharge action is configured without discharge_floor_soc_pct: no discharge schedule can be produced.".into());
        }
    }
    PolicyWarnings { warnings, notices }
}

impl OctopusSiteCfg {
    pub fn validate(&self) -> Result<(), String> {
        if !self.api_key.is_empty() && !is_env_ref(&self.api_key) {
            return Err(
                "Octopus API key must be an environment reference such as ${OCTOPUS_API_KEY}"
                    .into(),
            );
        }
        if self.free_electricity_campaign_slug.trim().is_empty() {
            return Err("Octopus Free Electricity campaign slug is required".into());
        }
        for (label, value) in [
            (
                "Free Electricity events operation",
                &self.free_electricity_events_operation,
            ),
            ("Saving Sessions operation", &self.saving_sessions_operation),
            (
                "Saving Sessions join operation",
                &self.join_saving_sessions_event_operation,
            ),
            (
                "Weekend Happy Hour booking operation",
                &self.book_saving_sessions_weekend_happy_hour_event_operation,
            ),
        ] {
            if !is_graphql_identifier(value) {
                return Err(format!("Octopus {label} must be a GraphQL identifier"));
            }
        }
        if self.account_number.trim().is_empty() {
            return Err("Octopus account number is required".into());
        }
        if self.supply_point.trim().is_empty() {
            return Err("Octopus supply point (MPAN) is required".into());
        }
        if self.max_happy_hours_per_weekend > 2 {
            return Err("Octopus permits at most 2 Happy Hours per weekend".into());
        }
        self.policy.validate_named("Octopus")
    }

    pub fn redact(&self) -> Self {
        let mut redacted = self.clone();
        redacted.api_key = "***".into();
        redacted
    }

    pub fn keep_api_key_if_redacted(&mut self, current: &Self) {
        if self.api_key == "***" {
            self.api_key.clone_from(&current.api_key);
        }
    }
}

impl FlexPolicy {
    pub fn validate(&self) -> Result<(), String> {
        self.validate_named("Energy provider")
    }

    fn validate_named(&self, label: &str) -> Result<(), String> {
        if self.state_path.trim().is_empty() {
            return Err(format!("{label} state path is required"));
        }
        if self
            .charge_power_w
            .is_some_and(|value| !value.is_finite() || value < 0.0)
        {
            return Err(format!("{label} charge power must be a non-negative number of watts"));
        }
        if self
            .discharge_power_w
            .is_some_and(|value| !value.is_finite() || value <= 0.0)
        {
            return Err(format!("{label} discharge power must be a positive number of watts"));
        }
        if self
            .free_import_cap_kwh
            .is_some_and(|value| !value.is_finite() || value < 0.0)
        {
            return Err(format!("{label} free import cap must be a non-negative number of kWh"));
        }
        if self
            .target_soc_pct
            .is_some_and(|value| !value.is_finite() || !(0.0..=100.0).contains(&value))
        {
            return Err(format!("{label} target SOC must be between 0 and 100"));
        }
        if self
            .discharge_floor_soc_pct
            .is_some_and(|value| !value.is_finite() || !(0.0..=100.0).contains(&value))
        {
            return Err(format!("{label} discharge floor SOC must be between 0 and 100"));
        }
        Tz::from_str(&self.timezone)
            .map_err(|_| format!("unknown inverter timezone {:?}", self.timezone))?;
        Ok(())
    }

}

impl Default for OctopusSiteCfg {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            account_number: String::new(),
            supply_point: String::new(),
            include_dev_events: false,
            free_electricity_campaign_slug: free_electricity_campaign_slug_default(),
            free_electricity_events_operation: free_electricity_events_operation_default(),
            saving_sessions_operation: saving_sessions_operation_default(),
            join_saving_sessions_event_operation: join_saving_sessions_event_operation_default(),
            book_saving_sessions_weekend_happy_hour_event_operation:
                book_saving_sessions_weekend_happy_hour_event_operation_default(),
            max_happy_hours_per_weekend: max_happy_hours_per_weekend_default(),
            policy: FlexPolicy::default(),
            declared_as_provider: false,
        }
    }
}

impl Default for FlexPolicy {
    fn default() -> Self {
        Self {
            poll_ms: None,
            state_path: octopus_state_path_default(),
            auto_join: false,
            dry_run: dry_run_default(),
            charge_power_w: None,
            discharge_power_w: None,
            free_import_cap_kwh: free_import_cap_kwh_default(),
            target_soc_pct: None,
            discharge_floor_soc_pct: None,
            timezone: timezone_default(),
            actions: FlexActionMap::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkMode {
    SelfUse,
    Feedin,
    Backup,
    ForceCharge,
    ForceDischarge,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntendedScheduleGroup {
    pub start_hour: u8,
    pub start_minute: u8,
    pub end_hour: u8,
    pub end_minute: u8,
    pub work_mode: WorkMode,
    pub fd_pwr: Option<f64>,
    pub fd_soc: Option<f64>,
    pub min_soc_on_grid: Option<f64>,
    pub max_soc: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleIntent {
    NoAction { kind: FlexEventKind },
    Group(IntendedScheduleGroup),
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ScheduleMapError {
    #[error("ForceCharge requires an upstream-confirmed import incentive")]
    UnconfirmedImportIncentive,
    #[error("event window is empty or inverted")]
    InvalidWindow,
    #[error("unknown inverter timezone {0:?}")]
    UnknownTimezone(String),
    #[error("event window crosses inverter-local midnight")]
    CrossesLocalMidnight,
    #[error("TURN_DOWN saving sessions cannot force-charge")]
    UnsafeTurnDownForceCharge,
    #[error("ForceDischarge requires discharge power and discharge floor SOC policy")]
    MissingDischargePolicy,
}

/// Shorten a charge window so `charge_power_w` cannot import more than `cap_kwh`.
///
/// Keeping the requested power and shortening the duration preserves the inverter's
/// known charge behaviour; reducing `fd_pwr` could be interpreted as a limit rather
/// than a target and would make the imported energy less predictable.
pub fn cap_charge_window_end_ms(
    start_ms: i64,
    end_ms: i64,
    charge_power_w: Option<f64>,
    cap_kwh: Option<f64>,
) -> i64 {
    let (Some(charge_power_w), Some(cap_kwh)) = (charge_power_w, cap_kwh) else {
        return end_ms;
    };
    if end_ms <= start_ms
        || !charge_power_w.is_finite()
        || charge_power_w <= 0.0
        || !cap_kwh.is_finite()
        || cap_kwh < 0.0
    {
        return end_ms;
    }

    let window_ms = end_ms.saturating_sub(start_ms) as f64;
    let capped_ms = cap_kwh * 3_600_000_000.0 / charge_power_w;
    if capped_ms >= window_ms {
        end_ms
    } else {
        start_ms.saturating_add(capped_ms.floor() as i64)
    }
}

pub fn event_to_schedule(
    event: &FlexEvent,
    policy: &FlexPolicy,
) -> Result<ScheduleIntent, ScheduleMapError> {
    if event.end_ms <= event.start_ms {
        return Err(ScheduleMapError::InvalidWindow);
    }
    let action = policy.actions.for_kind(event.kind);
    if action == FlexAction::NoAction {
        return Ok(ScheduleIntent::NoAction { kind: event.kind });
    }
    if event.kind.safety_class() == FlexSafetyClass::DemandTurnDown && action == FlexAction::ForceCharge {
        return Err(ScheduleMapError::UnsafeTurnDownForceCharge);
    }

    if event.kind.participation() == FlexParticipation::ProviderDefault
        && action == FlexAction::ForceCharge
        && (event.kind.safety_class() != FlexSafetyClass::ImportIncentive || !event.confirmed_upstream())
    {
        return Err(ScheduleMapError::UnconfirmedImportIncentive);
    }

    let end_ms =
        if matches!(
            (event.kind.safety_class(), event.kind.participation()),
            (FlexSafetyClass::ImportIncentive, FlexParticipation::CapacityBooking | FlexParticipation::ProviderDefault)
        ) && action == FlexAction::ForceCharge {
            cap_charge_window_end_ms(
                event.start_ms,
                event.end_ms,
                policy.charge_power_w,
                policy.free_import_cap_kwh,
            )
        } else {
            event.end_ms
        };
    if end_ms <= event.start_ms {
        return Ok(ScheduleIntent::NoAction { kind: event.kind });
    }

    let timezone = Tz::from_str(&policy.timezone)
        .map_err(|_| ScheduleMapError::UnknownTimezone(policy.timezone.clone()))?;
    let generic = event.kind.participation() == FlexParticipation::ProviderDefault;
    let start_ms = if generic {
        event.start_ms.saturating_add((60_000 - event.start_ms.rem_euclid(60_000)) % 60_000)
    } else {
        event.start_ms
    };
    let start = Utc
        .timestamp_millis_opt(start_ms)
        .single()
        .ok_or(ScheduleMapError::InvalidWindow)?
        .with_timezone(&timezone);
    // FoxESS scheduler end minutes are inclusive.  Its hidden default is
    // 00:00–23:59, and owner-created groups likewise end at :29/:59, which
    // establishes that convention.  The simulator independently models
    // `minute <= end`.  Therefore an Octopus [start, end) event ending on a
    // minute boundary must write the preceding minute: 11:00–12:00 becomes
    // 11:00–11:59.  Selecting the final instant in the exclusive window
    // preserves that rule and also keeps synthetic/non-minute-aligned inputs
    // in their final covered minute. Cloud telemetry is refreshed roughly
    // every five minutes, so it cannot establish this one-minute boundary.
    let inclusive_end_ms = if generic {
        let last_event_instant = Utc.timestamp_millis_opt(event.end_ms.saturating_sub(1))
            .single().ok_or(ScheduleMapError::InvalidWindow)?;
        let first_event_instant = Utc.timestamp_millis_opt(event.start_ms)
            .single().ok_or(ScheduleMapError::InvalidWindow)?;
        if first_event_instant.with_timezone(&timezone).date_naive()
            != last_event_instant.with_timezone(&timezone).date_naive()
        {
            return Err(ScheduleMapError::CrossesLocalMidnight);
        }
        end_ms.saturating_sub(end_ms.rem_euclid(60_000)).saturating_sub(1)
    } else {
        end_ms.saturating_sub(1)
    };
    if inclusive_end_ms < start_ms {
        return Ok(ScheduleIntent::NoAction { kind: event.kind });
    }
    let end = Utc
        .timestamp_millis_opt(inclusive_end_ms)
        .single()
        .ok_or(ScheduleMapError::InvalidWindow)?
        .with_timezone(&timezone);
    if (start.year(), start.month(), start.day()) != (end.year(), end.month(), end.day()) {
        return Err(ScheduleMapError::CrossesLocalMidnight);
    }

    let (work_mode, fd_pwr, fd_soc) = match action {
        FlexAction::NoAction => unreachable!("no-action returned above"),
        FlexAction::SelfUse => (WorkMode::SelfUse, None, None),
        FlexAction::Feedin => (WorkMode::Feedin, None, None),
        FlexAction::Backup => (WorkMode::Backup, None, None),
        FlexAction::ForceCharge => (
            WorkMode::ForceCharge,
            policy.charge_power_w,
            policy.target_soc_pct,
        ),
        FlexAction::ForceDischarge => {
            let (Some(power_w), Some(floor_soc_pct)) = (
                policy.discharge_power_w.filter(|power| power.is_finite() && *power > 0.0),
                policy.discharge_floor_soc_pct.filter(|floor| (0.0..=100.0).contains(floor)),
            )
            else {
                return Err(ScheduleMapError::MissingDischargePolicy);
            };
            (WorkMode::ForceDischarge, Some(power_w), Some(floor_soc_pct))
        }
    };
    Ok(ScheduleIntent::Group(IntendedScheduleGroup {
        start_hour: start.hour() as u8,
        start_minute: start.minute() as u8,
        end_hour: end.hour() as u8,
        end_minute: end.minute() as u8,
        work_mode,
        fd_pwr,
        fd_soc,
        min_soc_on_grid: None,
        max_soc: None,
    }))
}

fn default_charge_action() -> FlexAction {
    FlexAction::ForceCharge
}

fn default_no_action() -> FlexAction {
    FlexAction::NoAction
}

fn dry_run_default() -> bool {
    true
}

fn max_happy_hours_per_weekend_default() -> u32 {
    2
}

fn free_import_cap_kwh_default() -> Option<f64> {
    Some(16.0)
}

fn timezone_default() -> String {
    "Europe/London".into()
}

fn octopus_state_path_default() -> String {
    "octopus-state.json".into()
}

fn free_electricity_campaign_slug_default() -> String {
    "free_electricity".into()
}

fn free_electricity_events_operation_default() -> String {
    "customerFlexibilityCampaignEvents".into()
}

fn saving_sessions_operation_default() -> String {
    "savingSessions".into()
}

fn join_saving_sessions_event_operation_default() -> String {
    "joinSavingSessionsEvent".into()
}

fn book_saving_sessions_weekend_happy_hour_event_operation_default() -> String {
    "bookSavingSessionsWeekendHappyHourEvent".into()
}

/// An Octopus secret/identifier reference must be an `${ENV_VAR}` reference so a
/// plaintext credential can never be committed to config. Mirrors the site-level
/// check in `domain::site`.
fn is_env_ref(value: &str) -> bool {
    let Some(name) = value
        .strip_prefix("${")
        .and_then(|value| value.strip_suffix('}'))
    else {
        return false;
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_graphql_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> OctopusSiteCfg {
        OctopusSiteCfg {
            api_key: "${OCTOPUS_API_KEY}".into(),
            account_number: "A-1".into(),
            supply_point: "1234567890123".into(),
            max_happy_hours_per_weekend: 2,
            policy: crate::domain::FlexPolicy {
                auto_join: false,
                dry_run: true,
                charge_power_w: Some(5_000.0),
                discharge_power_w: Some(10_000.0),
                free_import_cap_kwh: Some(16.0),
                target_soc_pct: Some(90.0),
                discharge_floor_soc_pct: Some(40.0),
                timezone: "Europe/London".into(),
                actions: FlexActionMap::default(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn forced_charging_warnings_follow_the_auto_join_gate() {
        let mut config = OctopusSiteCfg {
            policy: crate::domain::FlexPolicy {
                auto_join: true,
                dry_run: false,
                charge_power_w: None,
                target_soc_pct: None,
                discharge_power_w: None,
                discharge_floor_soc_pct: None,
                actions: FlexActionMap {
                    free_electricity: FlexAction::NoAction,
                    weekend_happy_hour: FlexAction::NoAction,
                    saving_session_turn_down: FlexAction::NoAction,
                    saving_session_turn_up: FlexAction::NoAction,
                    ..Default::default()
                },
                ..policy().policy
            },
            ..policy()
        };
        let PolicyWarnings { warnings, notices } = policy_warnings(&config);
        assert_eq!(warnings.len(), 1);
        assert_eq!(notices.len(), 3);
        assert_eq!(warnings[0], "Auto-join books Weekend Happy Hours, but the Happy Hour action is 'no action': no inverter charge will be scheduled.");
        assert!(notices[0].contains("turn-down Saving Sessions"));
        assert!(notices[1].contains("turn-up Saving Sessions"));
        assert!(notices[2].contains("Free Electricity sessions need no join"));
        config.auto_join = false;
        assert_eq!(policy_warnings(&config), PolicyWarnings {
            warnings: vec![],
            notices: vec![notices[2].clone()],
        });
    }

    #[test]
    fn accepted_risk_notices_require_auto_join_and_saving_sessions() {
        let mut config = policy();
        config.auto_join = true;
        config.dry_run = false;
        config.charge_power_w = Some(10_500.0);
        config.actions.saving_session_turn_up = FlexAction::NoAction;
        // Both kinds are joined regardless of action: intentional no-action
        // still deserves an advisory, but must not imply a broken charge policy.
        let result = policy_warnings(&config);
        assert!(result.warnings.is_empty());
        assert_eq!(result.notices.len(), 2);
        assert!(result.notices.iter().all(|notice| notice.contains("Saving Sessions")));
    }

    #[test]
    fn limited_charge_policy_has_no_warnings() {
        let config = OctopusSiteCfg {
            policy: crate::domain::FlexPolicy {
                auto_join: true,
                dry_run: false,
                charge_power_w: Some(5_000.0),
                target_soc_pct: Some(90.0),
                free_import_cap_kwh: Some(16.0),
                actions: FlexActionMap {
                    free_electricity: FlexAction::ForceCharge,
                    weekend_happy_hour: FlexAction::ForceCharge,
                    saving_session_turn_down: FlexAction::NoAction,
                    saving_session_turn_up: FlexAction::NoAction,
                    ..Default::default()
                },
                ..policy().policy
            },
            ..policy()
        };
        let result = policy_warnings(&config);
        assert!(result.warnings.is_empty());
        assert_eq!(result.notices.len(), 2);
    }

    #[test]
    fn missing_charge_values_are_unspecified_not_blocked() {
        for (power, soc, count) in [
            (true, true, 0),
            (false, true, 1),
            (true, false, 1),
            (false, false, 2),
        ] {
            let mut config = policy();
            config.charge_power_w = power.then_some(5_000.0);
            config.target_soc_pct = soc.then_some(90.0);
            let warnings = policy_warnings(&config).warnings;
            assert_eq!(warnings.len(), count);
            assert!(warnings
                .iter()
                .all(|warning| warning.contains("unspecified")));
            let intent = event_to_schedule(
                &event(FlexEventKind::FreeElectricity, 1_800_000, 3_600_000),
                &config,
            )
            .unwrap();
            let ScheduleIntent::Group(group) = intent else {
                panic!("charge still produces a group")
            };
            assert_eq!(group.fd_pwr, config.charge_power_w);
            assert_eq!(group.fd_soc, config.target_soc_pct);
        }
    }

    #[test]
    fn missing_discharge_values_block_only_force_discharge() {
        for action in [
            FlexAction::NoAction,
            FlexAction::SelfUse,
            FlexAction::Feedin,
            FlexAction::Backup,
            FlexAction::ForceCharge,
            FlexAction::ForceDischarge,
        ] {
            for (power, soc) in [(true, true), (false, true), (true, false), (false, false)] {
                let mut config = policy();
                config.actions.free_electricity = action;
                config.discharge_power_w = power.then_some(5_000.0);
                config.discharge_floor_soc_pct = soc.then_some(40.0);
                let warnings = policy_warnings(&config).warnings;
                let discharge = warnings
                    .iter()
                    .filter(|warning| warning.contains("force-discharge"))
                    .collect::<Vec<_>>();
                assert_eq!(
                    discharge.len(),
                    if action == FlexAction::ForceDischarge {
                        usize::from(!power) + usize::from(!soc)
                    } else {
                        0
                    }
                );
                assert!(discharge
                    .iter()
                    .all(|warning| warning.contains("no discharge schedule can be produced")));
                if action == FlexAction::ForceDischarge {
                    assert_eq!(
                        event_to_schedule(
                            &event(FlexEventKind::FreeElectricity, 1_800_000, 3_600_000),
                            &config
                        )
                        .is_ok(),
                        power && soc
                    );
                }
            }
        }
    }

    fn event(kind: FlexEventKind, start_ms: i64, end_ms: i64) -> FlexEvent {
        FlexEvent {
            code: "event-1".into(),
            name: "Test event".into(),
            start_ms,
            end_ms,
            kind,
            joined: true,
            provider: "octopus".into(),
            upstream_confirmed: true,
            octopus_confirmed: true,
            capacity_status: FlexCapacityStatus::Unknown,
            reward_points_per_kwh: None,
        }
    }

    #[test]
    fn octopus_api_key_names_allow_mixed_case_without_accepting_literal_secrets() {
        let mut config = policy();
        for reference in ["${OCTOPUS_API_Site_A}", "${OCTOPUS_API_Site_B}", "${octopus_key_2}"] {
            config.api_key = reference.into();
            assert!(config.validate().is_ok(), "valid reference: {reference}");
        }
        for invalid in ["sk_live_example", "${}", "${2KEY}", "${KEY-NAME}", "${KEY NAME}", "${KEY}suffix", "${KÉY}"] {
            config.api_key = invalid.into();
            assert!(config.validate().is_err(), "invalid reference: {invalid}");
        }
    }

    #[test]
    fn weekend_cap_defaults_to_two_and_validates_zero_through_two() {
        let input = "api_key = '${OCTOPUS_API_KEY}'\naccount_number = 'A-TEST'\nsupply_point = '1234567890123'\n";
        let default: OctopusSiteCfg = toml::from_str(input).unwrap();
        assert_eq!(default.max_happy_hours_per_weekend, 2);
        for cap in 0..=2 {
            let configured: OctopusSiteCfg = toml::from_str(&format!("{input}max_happy_hours_per_weekend = {cap}\n")).unwrap();
            assert_eq!(configured.max_happy_hours_per_weekend, cap);
            assert!(configured.validate().is_ok());
        }
        let mut invalid = default;
        invalid.max_happy_hours_per_weekend = 3;
        assert!(invalid.validate().is_err(), "never accept more than Octopus's weekend maximum");
        assert!(toml::from_str::<OctopusSiteCfg>(&format!("{input}max_happy_hours_per_weekend = -1\n")).is_err());
    }

    #[test]
    fn turn_down_never_maps_to_force_charge() {
        let mut policy = policy();
        policy.actions.saving_session_turn_down = FlexAction::ForceCharge;
        let event = event(
            FlexEventKind::SavingSessionTurnDown,
            1_786_447_200_000,
            1_786_450_800_000,
        );

        assert_eq!(
            event_to_schedule(&event, &policy),
            Err(ScheduleMapError::UnsafeTurnDownForceCharge)
        );
    }

    #[test]
    fn turn_down_defaults_to_typed_no_action() {
        let event = event(
            FlexEventKind::SavingSessionTurnDown,
            1_786_447_200_000,
            1_786_450_800_000,
        );
        assert_eq!(
            event_to_schedule(&event, &policy()),
            Ok(ScheduleIntent::NoAction {
                kind: FlexEventKind::SavingSessionTurnDown
            })
        );
    }

    #[test]
    fn weekend_happy_hour_maps_to_force_charge() {
        let event = event(
            FlexEventKind::WeekendHappyHour,
            1_786_447_200_000,
            1_786_450_800_000,
        );
        let ScheduleIntent::Group(group) = event_to_schedule(&event, &policy()).unwrap() else {
            panic!("expected a scheduler group");
        };
        assert_eq!(group.work_mode, WorkMode::ForceCharge);
        assert_eq!(group.fd_pwr, Some(5_000.0));
        assert_eq!(group.fd_soc, Some(90.0));
    }

    #[test]
    fn turn_down_force_discharge_uses_discharge_policy() {
        let mut policy = policy();
        policy.actions.saving_session_turn_down = FlexAction::ForceDischarge;
        let event = event(
            FlexEventKind::SavingSessionTurnDown,
            1_786_447_200_000,
            1_786_450_800_000,
        );

        let ScheduleIntent::Group(group) = event_to_schedule(&event, &policy).unwrap() else {
            panic!("expected a scheduler group");
        };
        assert_eq!(group.work_mode, WorkMode::ForceDischarge);
        assert_eq!(group.fd_pwr, policy.discharge_power_w);
        assert_eq!(group.fd_soc, policy.discharge_floor_soc_pct);
        // FoxESS interprets fdSoc as the discharge floor, never the charge target.
        assert_ne!(group.fd_soc, policy.target_soc_pct);
    }

    #[test]
    fn turn_down_force_discharge_requires_both_discharge_policy_fields() {
        let event = event(
            FlexEventKind::SavingSessionTurnDown,
            1_786_447_200_000,
            1_786_450_800_000,
        );
        for (discharge_power_w, discharge_floor_soc_pct) in
            [(None, Some(40.0)), (Some(10_000.0), None)]
        {
            let mut policy = policy();
            policy.actions.saving_session_turn_down = FlexAction::ForceDischarge;
            policy.discharge_power_w = discharge_power_w;
            policy.discharge_floor_soc_pct = discharge_floor_soc_pct;

            assert_eq!(
                event_to_schedule(&event, &policy),
                Err(ScheduleMapError::MissingDischargePolicy)
            );
        }
    }

    #[test]
    fn charge_window_inside_free_cap_is_unchanged() {
        let start_ms = 1_000_000;
        let end_ms = start_ms + 60 * 60 * 1_000;
        assert_eq!(
            cap_charge_window_end_ms(start_ms, end_ms, Some(5_000.0), Some(16.0)),
            end_ms
        );
    }

    #[test]
    fn charge_window_over_free_cap_is_shortened() {
        let start_ms = 1_000_000;
        let end_ms = start_ms + 60 * 60 * 1_000;
        assert_eq!(
            cap_charge_window_end_ms(start_ms, end_ms, Some(20_000.0), Some(16.0)),
            start_ms + 48 * 60 * 1_000
        );
    }

    #[test]
    fn happy_hour_schedule_uses_the_capped_window() {
        let mut policy = policy();
        policy.charge_power_w = Some(20_000.0);
        let event = event(
            FlexEventKind::WeekendHappyHour,
            1_786_537_800_000,
            1_786_541_400_000,
        );

        let ScheduleIntent::Group(group) = event_to_schedule(&event, &policy).unwrap() else {
            panic!("expected a scheduler group");
        };
        assert_eq!((group.start_hour, group.start_minute), (13, 30));
        assert_eq!((group.end_hour, group.end_minute), (14, 17));
        assert_eq!(group.fd_pwr, Some(20_000.0));
    }

    #[test]
    fn force_discharge_is_not_shortened_by_the_happy_hour_import_cap() {
        let mut policy = policy();
        policy.actions.weekend_happy_hour = FlexAction::ForceDischarge;
        policy.charge_power_w = Some(20_000.0);
        let event = event(
            FlexEventKind::WeekendHappyHour,
            1_786_537_800_000,
            1_786_541_400_000,
        );

        let ScheduleIntent::Group(group) = event_to_schedule(&event, &policy).unwrap() else {
            panic!("expected a scheduler group");
        };
        assert_eq!(group.work_mode, WorkMode::ForceDischarge);
        assert_eq!((group.start_hour, group.start_minute), (13, 30));
        assert_eq!((group.end_hour, group.end_minute), (14, 29));
    }

    #[test]
    fn absent_or_zero_charge_power_leaves_window_unchanged() {
        let start_ms = 1_000_000;
        let end_ms = start_ms + 60 * 60 * 1_000;
        assert_eq!(
            cap_charge_window_end_ms(start_ms, end_ms, None, Some(16.0)),
            end_ms
        );
        assert_eq!(
            cap_charge_window_end_ms(start_ms, end_ms, Some(0.0), Some(16.0)),
            end_ms
        );
    }

    #[test]
    fn rejects_a_window_crossing_local_midnight() {
        // 22:30–00:30 UTC is 23:30–01:30 in Europe/London (BST).
        let event = event(
            FlexEventKind::FreeElectricity,
            1_786_573_800_000,
            1_786_581_000_000,
        );
        assert_eq!(
            event_to_schedule(&event, &policy()),
            Err(ScheduleMapError::CrossesLocalMidnight)
        );
    }

    #[test]
    fn free_electricity_uses_inverter_local_time() {
        // 2026-08-12 12:30–14:00 UTC is 13:30–15:00 in Europe/London (BST).
        let event = event(
            FlexEventKind::FreeElectricity,
            1_786_537_800_000,
            1_786_543_200_000,
        );
        let ScheduleIntent::Group(group) = event_to_schedule(&event, &policy()).unwrap() else {
            panic!("expected a scheduler group");
        };
        assert_eq!((group.start_hour, group.start_minute), (13, 30));
        assert_eq!((group.end_hour, group.end_minute), (14, 59));
        assert_eq!(group.work_mode, WorkMode::ForceCharge);
        assert_eq!(group.fd_pwr, Some(5_000.0));
        assert_eq!(group.fd_soc, Some(90.0));
    }

    #[test]
    fn octopus_site_cfg_toml_round_trips_discharge_policy_when_present_or_absent() {
        let present = policy();
        let present_toml = toml::to_string(&present).unwrap();
        assert!(present_toml.contains("discharge_power_w = 10000.0"));
        assert!(present_toml.contains("discharge_floor_soc_pct = 40.0"));
        assert_eq!(
            toml::from_str::<OctopusSiteCfg>(&present_toml).unwrap(),
            present
        );

        let mut absent = policy();
        absent.discharge_power_w = None;
        absent.discharge_floor_soc_pct = None;
        let absent_toml = toml::to_string(&absent).unwrap();
        assert!(!absent_toml.contains("discharge_power_w"));
        assert!(!absent_toml.contains("discharge_floor_soc_pct"));
        assert_eq!(
            toml::from_str::<OctopusSiteCfg>(&absent_toml).unwrap(),
            absent
        );
    }

    #[test]
    fn octopus_site_cfg_rejects_invalid_discharge_policy_values() {
        let mut invalid_power = policy();
        invalid_power.discharge_power_w = Some(0.0);
        assert_eq!(
            invalid_power.validate(),
            Err("Octopus discharge power must be a positive number of watts".into())
        );

        let mut invalid_floor = policy();
        invalid_floor.discharge_floor_soc_pct = Some(100.1);
        assert_eq!(
            invalid_floor.validate(),
            Err("Octopus discharge floor SOC must be between 0 and 100".into())
        );
    }

    #[test]
    fn scheduler_end_minute_is_inclusive_while_event_end_is_exclusive() {
        let start_ms = Utc
            .with_ymd_and_hms(2026, 1, 2, 11, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let end_ms = Utc
            .with_ymd_and_hms(2026, 1, 2, 12, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let ScheduleIntent::Group(group) = event_to_schedule(
            &event(FlexEventKind::FreeElectricity, start_ms, end_ms),
            &policy(),
        )
        .unwrap() else {
            panic!("expected a scheduler group");
        };

        assert_eq!((group.start_hour, group.start_minute), (11, 0));
        assert_eq!((group.end_hour, group.end_minute), (11, 59));
    }

    #[test]
    fn import_in_the_first_minute_after_a_credit_window_is_paid() {
        let start_ms = Utc
            .with_ymd_and_hms(2026, 1, 2, 11, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let end_ms = Utc
            .with_ymd_and_hms(2026, 1, 2, 12, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let event = event(FlexEventKind::FreeElectricity, start_ms, end_ms);

        assert_eq!(
            credited_import_kwh(&event, false, end_ms, 0.175, 0.0, "Europe/London"),
            0.0,
            "an old 11:00–12:00 inclusive FoxESS group must be charged for 12:00"
        );
    }
}
