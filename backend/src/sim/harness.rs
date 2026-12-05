//! Drives the production Octopus tick against captured facts and a wire-level
//! FoxESS simulator.  Nothing in here is linked by the live binary.
use crate::adapters::foxess::{Clock, FoxessSource};
use crate::adapters::toml_config::TomlConfig;
use crate::app::{
    MONEY_BREAKER_LIMIT_KWH, OctopusEventCache, OctopusStateStore, OctopusTickContext,
    SimFaultConfig, money_breaker_tick_with_meter, octopus_tick, purge_expired_receipts_at_startup,
    watchdog_tick,
};
use crate::domain::{
    FlexCapacityStatus, FlexEvent, FlexEventKind, NotificationDispatcher, NotificationSink,
    OctopusSiteCfg, OwnerNotification, ScheduleIntent, Telemetry,
    credited_import_kwh as shared_credited_import_kwh, event_to_schedule,
};
use crate::ports::{
    AlertRecord, ConfigRepo, FieldStats, FlexAuditRecord, FlexEventSource, FlexMutationError,
    HistPoint, HistoryStore, SeriesPoint, SeriesQuery,
};
use crate::sim::clock::SimClock;
use crate::sim::device::{SharedSimDevice, SimDevice, StoredGroup};
use crate::sim::fixtures::{JOINED_RESULTS_JSON, SAVING_SESSIONS_JSON, TelemetrySample, telemetry};
use crate::sim::invariants::{InvariantLog, Violation, provenance_name};
use crate::sim::ledger::{Ledger, Provenance};
use crate::sim::physics::{PhysicsParams, PhysicsState};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, Datelike, TimeZone, Timelike, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

const MINUTE_MS: i64 = 60_000;
const TICK_PHASE_MINUTE: i64 = 10;
/// Distinct simulator runs can share a process when Rust executes tests in
/// parallel; durable state must still be owned by one simulation only.
static NEXT_SIM_RUN: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    S1,
    S2,
    S3,
    S3DstWithoutOvernightGroup,
    S4,
    S5,
    S6,
    S7,
    S8,
    S9,
}

impl Scenario {
    pub fn parse(name: &str) -> Result<Self> {
        match name.to_ascii_lowercase().as_str() {
            "s1" => Ok(Self::S1),
            "s2" => Ok(Self::S2),
            "s3" => Ok(Self::S3),
            "s3_dst_without_overnight_group" => Ok(Self::S3DstWithoutOvernightGroup),
            "s4" => Ok(Self::S4),
            "s5" => Ok(Self::S5),
            "s6" => Ok(Self::S6),
            "s7" => Ok(Self::S7),
            "s8" => Ok(Self::S8),
            "s9" => Ok(Self::S9),
            _ => Err(anyhow!(
                "unknown scenario {name:?}; expected s1 through s9, s3_dst_without_overnight_group, or all"
            )),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::S1 => "s1",
            Self::S2 => "s2",
            Self::S3 => "s3",
            Self::S3DstWithoutOvernightGroup => "s3_dst_without_overnight_group",
            Self::S4 => "s4",
            Self::S5 => "s5",
            Self::S6 => "s6",
            Self::S7 => "s7",
            Self::S8 => "s8",
            Self::S9 => "s9",
        }
    }

    const ALL: [Self; 10] = [
        Self::S1,
        Self::S2,
        Self::S3,
        Self::S3DstWithoutOvernightGroup,
        Self::S4,
        Self::S5,
        Self::S6,
        Self::S7,
        Self::S8,
        Self::S9,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum S9Flip {
    Local0700,
    Local1000,
    Local1055,
    Local1115,
    Never,
}

impl S9Flip {
    const ALL: [Self; 5] = [
        Self::Local0700,
        Self::Local1000,
        Self::Local1055,
        Self::Local1115,
        Self::Never,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Local0700 => "flip Sunday 07:00 local",
            Self::Local1000 => "flip Sunday 10:00 local",
            Self::Local1055 => "flip Sunday 10:55 local",
            Self::Local1115 => "flip Sunday 11:15 local",
            Self::Never => "never flip",
        }
    }

    fn path_component(self) -> &'static str {
        match self {
            Self::Local0700 => "flip-0700",
            Self::Local1000 => "flip-1000",
            Self::Local1055 => "flip-1055",
            Self::Local1115 => "flip-1115",
            Self::Never => "never-flip",
        }
    }

    fn at_ms(self) -> Option<i64> {
        let value = match self {
            Self::Local0700 => "2026-10-04T06:00:00Z",
            Self::Local1000 => "2026-10-04T09:00:00Z",
            Self::Local1055 => "2026-10-04T09:55:00Z",
            Self::Local1115 => "2026-10-04T10:15:00Z",
            Self::Never => return None,
        };
        Some(parse_rfc3339(value).expect("constant S9 flip timestamp"))
    }
}

#[derive(Default)]
struct RecordingHistory {
    audits: Mutex<Vec<FlexAuditRecord>>,
    alerts: Mutex<Vec<AlertRecord>>,
}

impl RecordingHistory {
    fn audits(&self) -> Vec<FlexAuditRecord> {
        self.audits.lock().expect("history lock").clone()
    }
    fn alerts(&self) -> Vec<AlertRecord> {
        self.alerts.lock().expect("history lock").clone()
    }
}

#[derive(Default)]
struct RecordingNotifications(Mutex<Vec<OwnerNotification>>);

#[async_trait]
impl NotificationSink for RecordingNotifications {
    async fn deliver(&self, notification: OwnerNotification) -> Result<(), String> {
        self.0.lock().expect("notification lock").push(notification);
        Ok(())
    }
}

impl RecordingNotifications {
    fn notifications(&self) -> Vec<OwnerNotification> {
        self.0.lock().expect("notification lock").clone()
    }
}

#[async_trait]
impl HistoryStore for RecordingHistory {
    fn record(&self, _: HistPoint) {}
    fn record_alert(&self, alert: AlertRecord) {
        self.alerts.lock().expect("history lock").push(alert);
    }
    fn record_flex_audit(&self, audit: FlexAuditRecord) {
        self.audits.lock().expect("history lock").push(audit);
    }
    async fn series(&self, _: SeriesQuery) -> std::result::Result<Vec<SeriesPoint>, String> {
        Ok(Vec::new())
    }
    async fn stats(
        &self,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: i64,
        _: i64,
    ) -> std::result::Result<FieldStats, String> {
        Ok(FieldStats::default())
    }
    async fn alert_history(
        &self,
        _: Option<&str>,
        _: i64,
        _: i64,
    ) -> std::result::Result<Vec<AlertRecord>, String> {
        Ok(self.alerts())
    }
}

#[derive(Clone)]
struct SimEvent {
    event: FlexEvent,
    announce_ms: i64,
    booked: bool,
}

struct SimOctopus {
    clock: SimClock,
    events: Mutex<Vec<SimEvent>>,
    /// This is an expected-value allowance.  Live booking remains
    /// authoritative: the account API can still refuse it.
    tokens: Mutex<f64>,
}

impl SimOctopus {
    fn new(clock: SimClock, events: Vec<SimEvent>, tokens: f64) -> Self {
        Self {
            clock,
            events: Mutex::new(events),
            tokens: Mutex::new(tokens),
        }
    }

    fn captured(clock: SimClock, event_95_already_booked: bool) -> Result<Self> {
        let root: Value = serde_json::from_str(SAVING_SESSIONS_JSON)?;
        let mut events = Vec::new();
        for raw in root["events"]
            .as_array()
            .ok_or_else(|| anyhow!("saving-session fixture events"))?
        {
            let code = raw["code"].as_str().unwrap_or_default();
            if !matches!(
                code,
                "EVENT_916_011026"
                    | "EVENT_917_041026"
                    | "EVENT_918_041026"
                    | "EVENT_919_041026"
                    | "EVENT_920_041026"
            ) {
                continue;
            }
            let kind = match raw["eventType"].as_str() {
                Some("TURN_DOWN") => FlexEventKind::SavingSessionTurnDown,
                Some("TURN_UP") => FlexEventKind::SavingSessionTurnUp,
                Some("WEEKEND_HAPPY_HOUR") => FlexEventKind::WeekendHappyHour,
                other => return Err(anyhow!("unsupported captured event kind {other:?}")),
            };
            let start_ms = parse_rfc3339(raw["startAt"].as_str().unwrap_or_default())?;
            let event = FlexEvent {
                code: code.to_owned(),
                name: code.to_owned(),
                start_ms,
                end_ms: parse_rfc3339(raw["endAt"].as_str().unwrap_or_default())?,
                kind,
                joined: false,
                provider: "octopus".into(),
                upstream_confirmed: false,
                octopus_confirmed: false,
                capacity_status: if raw["capacityStatus"].as_str() == Some("AVAILABLE") {
                    FlexCapacityStatus::Available
                } else {
                    FlexCapacityStatus::Unknown
                },
                reward_points_per_kwh: None,
            };
            // These are observed first-seen times, not lead-time guesses.
            let announce_ms = match code {
                "EVENT_916_011026" => parse_rfc3339("2026-10-01T11:20:00Z")?,
                _ => parse_rfc3339("2026-10-01T15:39:49Z")?,
            };
            events.push(SimEvent {
                event,
                announce_ms,
                // S4 starts from Saturday's real-world situation: this hour
                // was already booked while writes were stopped. It is not an
                // invented automation booking, so no `book` audit is emitted.
                booked: event_95_already_booked && code == "EVENT_917_041026",
            });
        }
        // The pre-booked S4 hour has already consumed the two tokens.
        Ok(Self::new(
            clock,
            events,
            if event_95_already_booked { 0.0 } else { 2.0 },
        ))
    }

    fn for_scenario(clock: SimClock, scenario: Scenario, seed: Option<u64>) -> Result<Self> {
        if matches!(scenario, Scenario::S1 | Scenario::S4 | Scenario::S9) {
            return Self::captured(clock, matches!(scenario, Scenario::S4 | Scenario::S9));
        }
        let event = |code: &str,
                     start: &str,
                     end: &str,
                     kind,
                     announce: &str,
                     joined|
         -> Result<SimEvent> {
            Ok(SimEvent {
                event: FlexEvent {
                    code: code.into(),
                    name: code.into(),
                    start_ms: parse_rfc3339(start)?,
                    end_ms: parse_rfc3339(end)?,
                    kind,
                    joined,
                    provider: "octopus".into(),
                    upstream_confirmed: joined,
                    octopus_confirmed: joined,
                    capacity_status: FlexCapacityStatus::Available,
                    reward_points_per_kwh: None,
                },
                announce_ms: parse_rfc3339(announce)?,
                booked: joined,
            })
        };
        match scenario {
            Scenario::S2 => Ok(Self::new(
                clock,
                vec![
                    event(
                        "EVENT_909_270926",
                        "2026-09-27T10:00:00Z",
                        "2026-09-27T11:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2026-09-24T17:25:00Z",
                        false,
                    )?,
                    event(
                        "EVENT_910_270926",
                        "2026-09-27T11:00:00Z",
                        "2026-09-27T12:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2026-09-24T17:25:00Z",
                        false,
                    )?,
                    event(
                        "EVENT_911_270926",
                        "2026-09-27T12:00:00Z",
                        "2026-09-27T13:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2026-09-24T17:25:00Z",
                        false,
                    )?,
                    event(
                        "EVENT_912_270926",
                        "2026-09-27T13:00:00Z",
                        "2026-09-27T14:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2026-09-24T17:25:00Z",
                        false,
                    )?,
                ],
                1.0,
            )),
            Scenario::S3 => Ok(Self::new(
                clock,
                vec![
                    // 01:00–02:00 local occurs twice on the autumn transition.
                    event(
                        "DST_REPEAT_251026",
                        "2026-10-25T00:00:00Z",
                        "2026-10-25T02:00:00Z",
                        FlexEventKind::FreeElectricity,
                        "2026-10-24T12:00:00Z",
                        true,
                    )?,
                    event(
                        "DST_HAPPY_251026",
                        "2026-10-25T11:00:00Z",
                        "2026-10-25T12:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2026-10-22T12:00:00Z",
                        true,
                    )?,
                    event(
                        "DST_DOWN_251026",
                        "2026-10-25T17:00:00Z",
                        "2026-10-25T18:00:00Z",
                        FlexEventKind::SavingSessionTurnDown,
                        "2026-10-25T10:00:00Z",
                        true,
                    )?,
                ],
                0.0,
            )),
            Scenario::S3DstWithoutOvernightGroup => Ok(Self::new(
                clock,
                vec![
                    // 00:00Z→01:00Z crosses the skipped 01:00 local hour: the
                    // dateless 00:00–02:00 group is exercised on the spring jump.
                    event(
                        "DST_SKIP_280327",
                        "2027-03-28T00:10:00Z",
                        "2027-03-28T01:10:00Z",
                        FlexEventKind::FreeElectricity,
                        "2027-03-27T12:00:00Z",
                        true,
                    )?,
                    event(
                        "DST_HAPPY_280327",
                        "2027-03-28T11:00:00Z",
                        "2027-03-28T12:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2027-03-25T12:00:00Z",
                        true,
                    )?,
                    event(
                        "DST_DOWN_280327",
                        "2027-03-28T17:00:00Z",
                        "2027-03-28T18:00:00Z",
                        FlexEventKind::SavingSessionTurnDown,
                        "2027-03-28T10:00:00Z",
                        true,
                    )?,
                ],
                0.0,
            )),
            Scenario::S5 => Ok(Self::new(
                clock,
                vec![event(
                    "RESTART_HAPPY_041026",
                    "2026-10-04T10:00:00Z",
                    "2026-10-04T11:00:00Z",
                    FlexEventKind::WeekendHappyHour,
                    "2026-10-01T15:39:49Z",
                    true,
                )?],
                0.0,
            )),
            Scenario::S6 => Ok(Self::new(
                clock,
                vec![
                    event(
                        "FAULT_HAPPY_041026",
                        "2026-10-04T10:00:00Z",
                        "2026-10-04T11:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2026-10-01T15:39:49Z",
                        true,
                    )?,
                    event(
                        "OFFLINE_DOWN_051026",
                        "2026-10-05T01:00:00Z",
                        "2026-10-05T02:00:00Z",
                        FlexEventKind::SavingSessionTurnDown,
                        "2026-10-04T12:00:00Z",
                        true,
                    )?,
                ],
                0.0,
            )),
            Scenario::S7 => Ok(Self::new(
                clock,
                vec![
                    // All three groups are present before the first wipe.  The
                    // first restore deliberately reorders them; the final wipe is
                    // not restored, so cleanup must adopt AlreadyAbsent.
                    event(
                        "AXLE_RESTORE_HAPPY_011026",
                        "2026-10-01T10:00:00Z",
                        "2026-10-01T11:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2026-10-01T08:00:00Z",
                        true,
                    )?,
                    event(
                        "OWNER_EDIT_HAPPY_011026",
                        "2026-10-01T11:00:00Z",
                        "2026-10-01T12:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2026-10-01T08:00:00Z",
                        true,
                    )?,
                    event(
                        "AXLE_ABSENT_HAPPY_011026",
                        "2026-10-01T16:00:00Z",
                        "2026-10-01T19:00:00Z",
                        FlexEventKind::WeekendHappyHour,
                        "2026-10-01T08:00:00Z",
                        true,
                    )?,
                ],
                0.0,
            )),
            Scenario::S8 => Self::seeded(clock, seed.unwrap_or(0)),
            Scenario::S1 | Scenario::S4 | Scenario::S9 => unreachable!("handled above"),
        }
    }

    /// Deterministic, printable 30-day input calendar.  The clocked source
    /// still exposes each fact at its observed lead time; only the selection
    /// is pseudo-random, so a seed reproduces every actor and fault.
    fn seeded(clock: SimClock, seed: u64) -> Result<Self> {
        let mut random = seed ^ 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            random
        };
        let mut events = Vec::new();
        let london = chrono_tz::Europe::London;
        for day in 0..30_u32 {
            let date = chrono::NaiveDate::from_ymd_opt(2026, 10, day + 1).expect("October date");
            let at = |hour, minute| {
                london
                    .with_ymd_and_hms(date.year(), date.month(), date.day(), hour, minute, 0)
                    .single()
                    .expect("ordinary local simulated time")
                    .with_timezone(&Utc)
                    .timestamp_millis()
            };
            let code_prefix = format!("SOAK_{seed:02}_{day:02}");
            let weekend = matches!(date.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun);
            let has_power_down = !weekend && next() % 3 != 0;
            if weekend {
                let start_ms = at(10, 0);
                events.push(SimEvent {
                    event: FlexEvent {
                        code: format!("{code_prefix}_HAPPY"),
                        name: "Seeded Weekend Happy Hour".into(),
                        start_ms,
                        end_ms: at(11, 0),
                        kind: FlexEventKind::WeekendHappyHour,
                        joined: false,
                        provider: "octopus".into(),
                        upstream_confirmed: false,
                        octopus_confirmed: false,
                        capacity_status: FlexCapacityStatus::Available,
                        reward_points_per_kwh: None,
                    },
                    announce_ms: start_ms - 3 * 24 * 60 * MINUTE_MS,
                    booked: false,
                });
            } else if has_power_down {
                let start_ms = at(17, 0);
                events.push(SimEvent {
                    event: FlexEvent {
                        code: format!("{code_prefix}_DOWN"),
                        name: "Seeded Power Down".into(),
                        start_ms,
                        end_ms: at(18, 0),
                        kind: FlexEventKind::SavingSessionTurnDown,
                        joined: false,
                        provider: "octopus".into(),
                        upstream_confirmed: false,
                        octopus_confirmed: false,
                        capacity_status: FlexCapacityStatus::Available,
                        reward_points_per_kwh: None,
                    },
                    announce_ms: at(11, 20),
                    booked: false,
                });
            }
            // A weekday Power Down is paired with a preceding free window so
            // the recorded low-SoC replay cannot invent a floor breach.
            if has_power_down || day % 7 == (seed % 7) as u32 || next() % 5 == 0 {
                let start_ms = at(13, 0);
                events.push(SimEvent {
                    event: FlexEvent {
                        code: format!("{code_prefix}_FREE"),
                        name: "Seeded Free Electricity".into(),
                        start_ms,
                        end_ms: at(14, 0),
                        kind: FlexEventKind::FreeElectricity,
                        joined: false,
                        provider: "octopus".into(),
                        upstream_confirmed: false,
                        octopus_confirmed: false,
                        capacity_status: FlexCapacityStatus::Available,
                        reward_points_per_kwh: None,
                    },
                    announce_ms: start_ms - 2 * 24 * 60 * MINUTE_MS,
                    booked: false,
                });
            }
        }
        // The captured account balance is one.  Successful Power Downs add
        // an expected 10/13 allowance; do not seed an invented random balance.
        Ok(Self::new(clock, events, 1.0))
    }

    fn facts(&self) -> Vec<FlexEvent> {
        self.events
            .lock()
            .expect("octopus lock")
            .iter()
            .map(|event| {
                let mut value = event.event.clone();
                value.joined = event.event.joined || event.booked;
                value.octopus_confirmed = value.joined;
                value
            })
            .collect()
    }

    fn booked(&self, code: &str) -> bool {
        self.events
            .lock()
            .expect("octopus lock")
            .iter()
            .any(|event| event.event.code == code && event.booked)
    }

    fn award_expected_power_down_success(&self) {
        *self.tokens.lock().expect("tokens lock") += power_down_calibration().success_probability();
    }
}

#[async_trait]
impl FlexEventSource for SimOctopus {
    fn capabilities(&self) -> crate::ports::ProviderCapabilities {
        crate::ports::ProviderCapabilities {
            requires_join: true,
            supports_booking: true,
            has_credits: true,
            weekly_booking_limit: Some(2),
            ..Default::default()
        }
    }

    async fn events(&self) -> std::result::Result<Vec<FlexEvent>, String> {
        let now = self.clock.now_ms();
        Ok(self
            .events
            .lock()
            .expect("octopus lock")
            .iter()
            .filter(|event| event.announce_ms <= now)
            .map(|event| {
                let mut value = event.event.clone();
                value.joined = event.event.joined || event.booked;
                value.octopus_confirmed = value.joined;
                value
            })
            .collect())
    }

    async fn join(&self, code: &str) -> std::result::Result<(), FlexMutationError> {
        let now = self.clock.now_ms();
        let mut events = self.events.lock().expect("octopus lock");
        let event = events
            .iter_mut()
            .find(|event| event.event.code == code)
            .ok_or_else(|| FlexMutationError {
                error_code: None,
                message: format!("unknown event {code}"),
            })?;
        if now >= event.event.start_ms {
            return Err(FlexMutationError { error_code: Some("OE-1308".into()), message: "Account ineligible to join Saving Sessions event. Account cannot join event after the start of the event.".into() });
        }
        event.event.joined = true;
        Ok(())
    }

    async fn book(&self, code: &str) -> std::result::Result<(), FlexMutationError> {
        let mut tokens = self.tokens.lock().expect("tokens lock");
        if *tokens + f64::EPSILON < 2.0 {
            return Err(FlexMutationError {
                error_code: Some("OE-1310".into()),
                message: "Insufficient tokens to book Weekend Happy Hour event.".into(),
            });
        }
        let mut events = self.events.lock().expect("octopus lock");
        let event = events
            .iter_mut()
            .find(|event| event.event.code == code)
            .ok_or_else(|| FlexMutationError {
                error_code: None,
                message: format!("unknown event {code}"),
            })?;
        *tokens -= 2.0;
        event.booked = true;
        Ok(())
    }
}

struct AxleEpisode {
    wipe_ms: i64,
    restore_ms: Option<i64>,
    snapshot: Option<Vec<StoredGroup>>,
    wiped: bool,
    restored: bool,
}

struct SimAxle {
    episodes: Vec<AxleEpisode>,
}

impl SimAxle {
    fn for_scenario(scenario: Scenario, seed: Option<u64>) -> Self {
        let episode = |wipe: &str, restore: Option<&str>| AxleEpisode {
            wipe_ms: parse_rfc3339(wipe).expect("constant Axle wipe timestamp"),
            restore_ms: restore
                .map(|value| parse_rfc3339(value).expect("constant Axle restore timestamp")),
            snapshot: None,
            wiped: false,
            restored: false,
        };
        // S7 deliberately has both the observed wipe/sorted-restore and the
        // separate no-restore branch.  Other scenarios must not inherit an
        // actor that was not specified for them.
        let episodes = if scenario == Scenario::S7 {
            vec![
                episode("2026-10-01T10:30:00Z", Some("2026-10-01T10:45:00Z")),
                episode("2026-10-01T17:00:00Z", None),
            ]
        } else if scenario == Scenario::S8 {
            // A deterministic-but-seed-varying third-party wipe/restore.
            // It is deliberately short and outside an event window; S7 is
            // the proof scenario for interference during delivery.
            let day = 2 + (seed.unwrap_or(0) % 20) as i64;
            let wipe = parse_rfc3339("2026-10-01T06:00:00Z").expect("constant soak epoch")
                + day * 24 * 60 * MINUTE_MS;
            vec![AxleEpisode {
                wipe_ms: wipe,
                restore_ms: Some(wipe + 5 * MINUTE_MS),
                snapshot: None,
                wiped: false,
                restored: false,
            }]
        } else {
            Vec::new()
        };
        Self { episodes }
    }

    fn apply(
        &mut self,
        now_ms: i64,
        clock: &SimClock,
        device: &SimDevice,
        timeline: &mut Vec<String>,
    ) {
        for episode in &mut self.episodes {
            if !episode.wiped && now_ms >= episode.wipe_ms {
                episode.snapshot = Some(device.groups());
                clock.set_ms(episode.wipe_ms);
                device.replace_groups(
                    vec![raw_group((18, 0, 19, 0), "ForceDischarge", 10_000.0, 10.0)],
                    Provenance::Axle,
                );
                clock.set_ms(now_ms);
                episode.wiped = true;
                timeline.push(format!(
                    "{} Axle replaced all groups with its 18:00–19:00 ForceDischarge",
                    iso(episode.wipe_ms)
                ));
            }
            if !episode.restored
                && episode
                    .restore_ms
                    .is_some_and(|restore_ms| now_ms >= restore_ms)
            {
                let restore_ms = episode.restore_ms.expect("checked above");
                let mut groups = episode.snapshot.clone().unwrap_or_default();
                groups.sort_by_key(|group| {
                    (
                        group.raw["startHour"].as_u64(),
                        group.raw["startMinute"].as_u64(),
                    )
                });
                clock.set_ms(restore_ms);
                device.replace_stored_groups(groups);
                clock.set_ms(now_ms);
                episode.restored = true;
                timeline.push(format!(
                    "{} Axle restored its snapshot sorted by start time",
                    iso(restore_ms)
                ));
            }
        }
    }

    fn overlaps(&self, event: &FlexEvent) -> bool {
        self.episodes.iter().any(|episode| {
            episode.wiped
                && episode.wipe_ms < event.end_ms
                && episode.restore_ms.unwrap_or(i64::MAX) >= event.start_ms
        })
    }
}

#[derive(Clone)]
struct Presence {
    provenance: Provenance,
    raw: Value,
    first_ms: i64,
    last_ms: i64,
}

struct RunResult {
    capacity_kwh: f64,
    timezone: chrono_tz::Tz,
    ledger: Ledger,
    audits: Vec<FlexAuditRecord>,
    alerts: Vec<AlertRecord>,
    notifications: Vec<OwnerNotification>,
    invariants: InvariantLog,
    presence: BTreeMap<String, Presence>,
    timeline: Vec<String>,
    mutation_attempts: BTreeMap<String, usize>,
    mutation_attempt_rates: BTreeMap<String, MutationAttemptRate>,
    events: Vec<FlexEvent>,
    booked: BTreeSet<String>,
    owner_blocked: Vec<OwnerBlocked>,
    axle_displaced: Vec<AxleDisplaced>,
    device_unreachable: Vec<DeviceUnreachable>,
    breaker_blocked: Vec<BreakerBlocked>,
    automation_device_writes: u64,
    money_breaker_tripped: bool,
    money_breaker_max_paid_kwh: f64,
    money_breaker_trip: Option<BreakerTrip>,
}

#[derive(Clone, Copy, Debug, Default)]
struct MutationAttemptRate {
    total: usize,
    worst_per_24h: usize,
}

/// INV-8 is not satisfied by this outcome: it is a visible, typed reason why
/// a user-configured group blocks an automation event.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OwnerBlocked {
    event_code: String,
    owner_group: String,
}

/// INV-8 is not satisfied by this outcome either: Axle displaced a group that
/// was otherwise scheduled correctly.  Keep it visible rather than treating
/// it as a pass.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AxleDisplaced {
    event_code: String,
}

/// The only device-unavailable classification.  It is intentionally narrow:
/// every in-window write must be a captured offline/timeout fault, paced by
/// the retry backoff, and the failure must be visible in the event audit trail.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DeviceUnreachable {
    event_code: String,
    attempts: usize,
}

/// A liveness result which was deliberately cut short by the durable money
/// breaker.  This is not an INV-8 pass: reports render it separately, with
/// the same persisted trip evidence that removed the group.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BreakerBlocked {
    event_code: String,
    tripped_at_ms: i64,
}

#[derive(Clone, Debug)]
struct BreakerTrip {
    at_ms: i64,
    paid_kwh: f64,
    paid_cost_gbp: f64,
    cause: String,
}

/// Owns all production seams and state used in one run. The only fake control
/// boundary is the FoxESS wire transport; scheduling is `FoxessSource` and
/// the loop is the production `octopus_tick`.
struct Simulation {
    scenario: Scenario,
    s9_flip: Option<S9Flip>,
    enabled: bool,
    clock: SimClock,
    device: SharedSimDevice,
    octopus: Arc<SimOctopus>,
    axle: SimAxle,
    state: Arc<OctopusStateStore>,
    state_path: PathBuf,
    cache: OctopusEventCache,
    history: Arc<RecordingHistory>,
    notification_sink: Arc<RecordingNotifications>,
    notifications: NotificationDispatcher,
    site_id: String,
    timezone: chrono_tz::Tz,
    policy: OctopusSiteCfg,
    control: FoxessSource,
    tick_context: OctopusTickContext,
    physics: PhysicsState,
    params: PhysicsParams,
    samples: Vec<TelemetrySample>,
    start_ms: i64,
    end_ms: i64,
    live_since_ms: Option<i64>,
}

impl Simulation {
    fn new(scenario: Scenario, capacity_kwh: f64, enabled: bool) -> Result<Self> {
        Self::new_with_s9_flip(
            scenario,
            capacity_kwh,
            enabled,
            None,
            None,
            None,
            SimFaultConfig::default(),
        )
    }

    fn new_with_sim_faults(
        scenario: Scenario,
        capacity_kwh: f64,
        enabled: bool,
        sim_faults: SimFaultConfig,
    ) -> Result<Self> {
        Self::new_with_s9_flip(
            scenario,
            capacity_kwh,
            enabled,
            None,
            None,
            None,
            sim_faults,
        )
    }

    fn new_seeded_soak(seed: u64, capacity_kwh: f64, enabled: bool) -> Result<Self> {
        // The ordinary soak intentionally reads the configured policy
        // unchanged.  The explicit comparison constructor below is only for
        // the second, `no_action`, policy arm in the report.
        Self::new_with_s9_flip(
            Scenario::S8,
            capacity_kwh,
            enabled,
            None,
            Some(seed),
            None,
            SimFaultConfig::default(),
        )
    }

    fn new_seeded_soak_with_turn_down(
        seed: u64,
        capacity_kwh: f64,
        enabled: bool,
        turn_down_action: crate::domain::FlexAction,
    ) -> Result<Self> {
        Self::new_with_s9_flip(
            Scenario::S8,
            capacity_kwh,
            enabled,
            None,
            Some(seed),
            Some(turn_down_action),
            SimFaultConfig::default(),
        )
    }

    fn new_s9(flip: S9Flip, capacity_kwh: f64) -> Result<Self> {
        Self::new_with_s9_flip(
            Scenario::S9,
            capacity_kwh,
            true,
            Some(flip),
            None,
            None,
            SimFaultConfig::default(),
        )
    }

    fn new_with_s9_flip(
        scenario: Scenario,
        capacity_kwh: f64,
        enabled: bool,
        s9_flip: Option<S9Flip>,
        seed: Option<u64>,
        s8_turn_down_action: Option<crate::domain::FlexAction>,
        sim_faults: SimFaultConfig,
    ) -> Result<Self> {
        let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/sim");
        let config_path = std::env::var_os("BESS_SIM_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| fixture_dir.join("sites.toml.fixture"));
        let cfg = TomlConfig { path: config_path }.load()?;
        let selected = std::env::var("BESS_SIM_SITE").ok();
        let mut candidates = cfg.sites.into_iter().filter_map(|site| {
            if selected.as_ref().is_some_and(|id| id != &site.id) { return None; }
            site.octopus.map(|policy| (site.id, policy))
        });
        let (site_id, mut policy) = candidates.next()
            .ok_or_else(|| anyhow!("No configured simulation site with an Octopus policy"))?;
        if candidates.next().is_some() {
            return Err(anyhow!(
                "Set BESS_SIM_SITE to select one of the configured Octopus sites"
            ));
        }
        let timezone = policy.timezone.parse().map_err(anyhow::Error::msg)?;
        // Scenario overrides deliberately retain every parser-derived policy value.
        if !matches!(scenario, Scenario::S4 | Scenario::S5 | Scenario::S9) {
            policy.dry_run = false;
            policy.auto_join = true;
        }
        if let Some(action) = s8_turn_down_action {
            policy.actions.saving_session_turn_down = action;
        }
        let (start, end) = scenario_window(scenario)?;
        let live_since_ms = (!policy.dry_run).then_some(start);
        let clock = SimClock::new(start);
        let mut baseline = vec![(
            raw_group((23, 31, 23, 59), "ForceCharge", 10_500.0, 55.0),
            Provenance::Owner,
        )];
        if !matches!(
            scenario,
            Scenario::S3DstWithoutOvernightGroup | Scenario::S6 | Scenario::S7
        ) {
            baseline.insert(
                0,
                (
                    raw_group((0, 0, 5, 29), "ForceCharge", 4854.0, 50.0),
                    Provenance::Owner,
                ),
            );
        }
        let device = Arc::new(SimDevice::new(clock.clone(), baseline));
        if scenario == Scenario::S5 {
            // The device accepted the schedule, but the process lost the
            // acknowledgement before it could persist the verified receipt.
            // A retry must adopt the existing group and record its receipt.
            device.add_fault(crate::sim::device::FaultWindow {
                start_ms: parse_rfc3339("2026-10-03T23:10:00Z")?,
                end_ms: parse_rfc3339("2026-10-03T23:15:00Z")?,
                path: "/op/v3/device/scheduler/enable".into(),
                fault: crate::sim::device::Fault::AcknowledgementLostAfterWrite,
            });
        }
        if scenario == Scenario::S6 {
            // The first same-day write receives a 41203 timeout,
            // then the production 15/30/60 ladder gets a clear attempt.
            device.add_fault(crate::sim::device::FaultWindow {
                start_ms: parse_rfc3339("2026-10-04T00:10:00Z")?,
                end_ms: parse_rfc3339("2026-10-04T00:15:00Z")?,
                path: "/op/v3/device/scheduler/enable".into(),
                fault: crate::sim::device::Fault::Timeout41203,
            });
            // The second event is offline throughout its useful window.  The
            // final retry is before end; none may escape past end_ms.
            device.add_fault(crate::sim::device::FaultWindow {
                start_ms: parse_rfc3339("2026-10-04T23:00:00Z")?,
                end_ms: parse_rfc3339("2026-10-05T02:00:00Z")?,
                path: "/op/v3/device/scheduler/enable".into(),
                fault: crate::sim::device::Fault::Offline41935,
            });
            // Cleanup's mutating request receives the captured gateway
            // failure once, then the next poll removes the receipt.
            device.add_fault(crate::sim::device::FaultWindow {
                start_ms: parse_rfc3339("2026-10-04T11:10:00Z")?,
                end_ms: parse_rfc3339("2026-10-04T11:15:00Z")?,
                path: "/op/v3/device/scheduler/enable".into(),
                fault: crate::sim::device::Fault::Gateway504,
            });
        }
        let transport: Arc<dyn crate::adapters::foxess::FoxessTransport> = device.clone();
        let sim_clock: Arc<dyn crate::adapters::foxess::Clock> = Arc::new(clock.clone());
        let control = FoxessSource::with_transport_and_clock("SIM-INVERTER", transport, sim_clock);
        let s8_policy_label = match s8_turn_down_action {
            Some(crate::domain::FlexAction::ForceDischarge) => "force-discharge",
            Some(crate::domain::FlexAction::NoAction) => "no-action",
            Some(_) => "other-action",
            None => "configured",
        };
        let suffix = format!(
            "bess-sim-{}-{}-{}-{}-{}-{}-{}",
            scenario.name(),
            s9_flip.map_or("standard", S9Flip::path_component),
            capacity_kwh as u32,
            seed.map_or_else(|| "unseeded".to_owned(), |seed| format!("seed-{seed}")),
            s8_policy_label,
            std::process::id(),
            NEXT_SIM_RUN.fetch_add(1, Ordering::Relaxed)
        );
        let state_path = std::env::temp_dir().join(suffix).join("octopus-state.json");
        if scenario == Scenario::S9 {
            let parent = state_path.parent().expect("sim state parent");
            std::fs::create_dir_all(parent)?;
            let mut fixture: Value = serde_json::from_slice(
                &std::fs::read(fixture_dir.join("octopus-state-legacy.json"))?,
            )?;
            let sites = fixture["sites"].as_object_mut()
                .ok_or_else(|| anyhow!("Legacy fixture has no site map"))?;
            if sites.len() != 1 {
                return Err(anyhow!("Legacy fixture must contain one site"));
            }
            let (_, state) = std::mem::take(sites).into_iter().next().unwrap();
            sites.insert(site_id.clone(), state);
            std::fs::write(&state_path, serde_json::to_vec(&fixture)?)?;
        }
        let state = Arc::new(OctopusStateStore::load(state_path.clone())?);
        let samples = telemetry();
        let octopus = Arc::new(SimOctopus::for_scenario(clock.clone(), scenario, seed)?);
        if scenario == Scenario::S8 {
            add_seeded_faults(&device, &octopus.facts(), seed.unwrap_or(0))?;
        }
        let notification_sink = Arc::new(RecordingNotifications::default());
        Ok(Self {
            scenario,
            s9_flip,
            enabled,
            clock: clock.clone(),
            device,
            octopus,
            axle: SimAxle::for_scenario(scenario, seed),
            state,
            state_path,
            cache: Arc::new(RwLock::new(HashMap::new())),
            history: Arc::new(RecordingHistory::default()),
            notifications: NotificationDispatcher::queued(notification_sink.clone()),
            notification_sink,
            site_id,
            timezone,
            policy,
            control,
            tick_context: OctopusTickContext::with_sim_faults(sim_faults),
            physics: PhysicsState::new(samples[0].soc_pct),
            params: PhysicsParams {
                battery_kwh: capacity_kwh,
                ..PhysicsParams::default()
            },
            samples,
            start_ms: start,
            end_ms: end,
            live_since_ms,
        })
    }

    async fn run(mut self) -> Result<RunResult> {
        let start = self.start_ms;
        let end = self.end_ms;
        let mut log = InvariantLog::default();
        let mut timeline = Vec::new();
        let mut presence = BTreeMap::new();
        let mut inv5_reported = BTreeSet::new();
        let mut settled_power_downs = BTreeSet::new();
        let mut credited_import_by_event = BTreeMap::new();
        // The simulated FoxESS counter is deliberately cumulative and feeds
        // the production breaker path; no simulator cost model participates
        // in deciding whether to trip.
        let mut grid_consumption_kwh = 1_000.0;
        let mut s7_owner_edit_applied = false;
        let restart_points = if self.scenario == Scenario::S5 {
            vec![
                parse_rfc3339("2026-10-02T12:10:00Z")?, // booked, event still days away
                parse_rfc3339("2026-10-04T10:30:00Z")?, // during active window
                parse_rfc3339("2026-10-04T22:59:00Z")?, // 23:59 local, pre-deadline
            ]
        } else if self.scenario == Scenario::S8 {
            vec![
                self.start_ms + 7 * 24 * 60 * MINUTE_MS + 8 * 60 * MINUTE_MS,
                self.start_ms + 18 * 24 * 60 * MINUTE_MS + 8 * 60 * MINUTE_MS,
            ]
        } else {
            Vec::new()
        };
        if self.enabled {
            let failures = purge_expired_receipts_at_startup(
                &self.site_id,
                &self.policy,
                Some(&self.control),
                &self.state,
                Some(self.history.as_ref()),
                &self.notifications,
                start,
            )
            .await;
            if !failures.is_empty() {
                timeline.push(format!(
                    "{} startup purge failures: {}",
                    iso(start),
                    failures.join("; ")
                ));
            }
        }
        for now in (start..end).step_by(MINUTE_MS as usize) {
            self.clock.set_ms(now);
            self.axle
                .apply(now, &self.clock, &self.device, &mut timeline);
            // The owner changes fdSoc while their event is still active.  It
            // must become a hand-off at cleanup, never another write by us.
            if self.scenario == Scenario::S7
                && !s7_owner_edit_applied
                && now >= parse_rfc3339("2026-10-01T11:30:00Z")?
            {
                s7_owner_edit_applied = self.device.owner_edit_group_fd_soc(12, 0, 73.0);
                if s7_owner_edit_applied {
                    timeline.push(format!(
                        "{} Owner changed OWNER_EDIT_HAPPY_011026 fdSoc to 73",
                        iso(now)
                    ));
                } else {
                    log.record(
                        "INV-10",
                        now,
                        "S7 owner edit could not find its scheduled group".into(),
                        0.0,
                    );
                }
            }
            let legacy_flip_due = matches!(self.scenario, Scenario::S4 | Scenario::S5)
                && now >= parse_rfc3339("2026-10-03T21:00:00Z")?;
            let s9_flip_due = self
                .s9_flip
                .is_some_and(|flip| flip.at_ms().is_some_and(|at| now >= at));
            if (legacy_flip_due || s9_flip_due) && self.policy.dry_run {
                self.policy.dry_run = false;
                self.live_since_ms = Some(now);
                if self.scenario != Scenario::S9 {
                    self.policy.auto_join = true;
                }
                timeline.push(format!(
                    "{} {} policy changed to dry_run=false, auto_join={}",
                    iso(now),
                    self.scenario.name(),
                    self.policy.auto_join
                ));
                if self.scenario == Scenario::S9 {
                    self.state = Arc::new(OctopusStateStore::load(self.state_path.clone())?);
                    let failures = purge_expired_receipts_at_startup(
                        &self.site_id,
                        &self.policy,
                        Some(&self.control),
                        &self.state,
                        Some(self.history.as_ref()),
                        &self.notifications,
                        now,
                    )
                    .await;
                    timeline.push(format!(
                        "{} S9 process restart + startup purge ({})",
                        iso(now),
                        if failures.is_empty() {
                            "ok"
                        } else {
                            "failures"
                        }
                    ));
                }
            }
            if restart_points.contains(&now) {
                self.state = Arc::new(OctopusStateStore::load(self.state_path.clone())?);
                let failures = purge_expired_receipts_at_startup(
                    &self.site_id,
                    &self.policy,
                    Some(&self.control),
                    &self.state,
                    Some(self.history.as_ref()),
                    &self.notifications,
                    now,
                )
                .await;
                timeline.push(format!(
                    "{} S5 process restart + startup purge ({})",
                    iso(now),
                    if failures.is_empty() {
                        "ok"
                    } else {
                        "failures"
                    }
                ));
            }
            let before_owner = owner_set(&self.device.groups());
            let writes_before = self.device.automation_writes();
            let legacy_booking_before = self.state.site(&self.site_id).contains_key("EVENT_917_041026");
            if self.enabled && now.rem_euclid(15 * MINUTE_MS) == TICK_PHASE_MINUTE * MINUTE_MS {
                let outcome = octopus_tick(
                    &self.site_id,
                    &self.policy,
                    self.octopus.as_ref(),
                    Some(&self.control),
                    &self.state,
                    &self.cache,
                    Some(self.history.as_ref()),
                    &self.notifications,
                    now,
                    &self.tick_context,
                )
                .await;
                if !outcome.failures.is_empty() {
                    timeline.push(format!(
                        "{} tick failures: {}",
                        iso(now),
                        outcome.failures.join("; ")
                    ));
                }
                let reloaded = OctopusStateStore::load(self.state_path.clone())?;
                if reloaded.site(&self.site_id) != self.state.site(&self.site_id) {
                    log.record(
                        "INV-10",
                        now,
                        "state file differs from in-memory store after tick".into(),
                        0.0,
                    );
                }
                if legacy_booking_before && !self.state.site(&self.site_id).contains_key("EVENT_917_041026") {
                    timeline.push(format!(
                        "{} EVENT_917_041026 durable state removed by production cleanup path",
                        iso(now)
                    ));
                }
            }
            if self.enabled
                && self.tick_context.watchdog_enabled()
                && now.rem_euclid(5 * MINUTE_MS) == 0
            {
                let failures = watchdog_tick(
                    &self.site_id,
                    &self.policy,
                    &self.control,
                    &self.state,
                    Some(self.history.as_ref()),
                    &self.notifications,
                    now,
                )
                .await;
                if !failures.is_empty() {
                    timeline.push(format!(
                        "{} watchdog failures: {}",
                        iso(now),
                        failures.join("; ")
                    ));
                }
            }
            if self.policy.dry_run && self.device.automation_writes() > writes_before {
                log.record(
                    "INV-7",
                    now,
                    "Automation wrote the device during dry_run".into(),
                    0.0,
                );
            }
            if self.device.automation_writes() > writes_before
                && owner_set(&self.device.groups()) != before_owner
            {
                log.record(
                    "INV-4",
                    now,
                    "Automation write altered an Owner group".into(),
                    0.0,
                );
            }
            let sample = sample_at(&self.samples, now);
            self.physics
                .step(now, sample.0, sample.1, &self.device, &self.params);
            grid_consumption_kwh += self
                .physics
                .ledger
                .rows
                .last()
                .map_or(0.0, |row| row.import_kwh);
            if self.enabled {
                let meter =
                    Telemetry::from_fields([("gridConsumption".to_owned(), grid_consumption_kwh)]);
                let failures = money_breaker_tick_with_meter(
                    &self.site_id,
                    &self.policy,
                    &self.control,
                    &self.state,
                    Some(self.history.as_ref()),
                    &self.notifications,
                    &meter,
                    now,
                )
                .await;
                if !failures.is_empty() {
                    timeline.push(format!(
                        "{} money breaker failures: {}",
                        iso(now),
                        failures.join("; ")
                    ));
                }
            }
            observe_presence(&mut presence, now, &self.device.groups());
            self.check_minute(now, &mut log, &mut credited_import_by_event);
            // The simulator's account allowance is explicitly an expected
            // value.  A real booking still relies on Octopus's own balance.
            for event in self.octopus.facts().into_iter().filter(|event| {
                event.kind == FlexEventKind::SavingSessionTurnDown
                    && event.joined
                    && now >= event.end_ms
            }) {
                if settled_power_downs.insert(event.code) {
                    self.octopus.award_expected_power_down_success();
                }
            }
            for (event, rate) in mutation_attempt_rates(&self.history.audits()) {
                if (rate.total > 50 || rate.worst_per_24h > 6)
                    && inv5_reported.insert(event.clone())
                {
                    log.record(
                        "INV-5",
                        now,
                        format!(
                            "{event} has {} mutation attempts total; worst rolling 24h rate is {}",
                            rate.total, rate.worst_per_24h
                        ),
                        0.0,
                    );
                }
            }
        }
        let audits = self.history.audits();
        if self.scenario == Scenario::S5
            && !audits.iter().any(|audit| {
                audit.event_code == "RESTART_HAPPY_041026"
                    && audit.action == "schedule_write"
                    && audit.outcome == "already_present"
            })
        {
            log.record(
                "INV-10",
                end.saturating_sub(MINUTE_MS),
                "S5 failed to adopt an identical group after the write acknowledgement was lost"
                    .into(),
                0.0,
            );
        }
        let booked = self
            .octopus
            .facts()
            .into_iter()
            .filter(|event| self.octopus.booked(&event.code))
            .map(|event| event.code)
            .collect();
        let events = self.octopus.facts();
        let (owner_blocked, axle_displaced, device_unreachable, breaker_blocked) =
            self.check_liveness(&events, &mut log, self.live_since_ms);
        // The recording sink is in-process and never performs network I/O;
        // yield so the bounded dispatcher can drain queued control outcomes.
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        Ok(RunResult {
            capacity_kwh: self.params.battery_kwh,
            timezone: self.timezone,
            ledger: self.physics.ledger,
            audits: audits.clone(),
            alerts: self.history.alerts(),
            notifications: self.notification_sink.notifications(),
            invariants: log,
            presence,
            timeline,
            mutation_attempts: mutation_attempts(&audits),
            mutation_attempt_rates: mutation_attempt_rates(&audits),
            events,
            booked,
            owner_blocked,
            axle_displaced,
            device_unreachable,
            breaker_blocked,
            automation_device_writes: self.device.automation_writes(),
            money_breaker_tripped: self.state.money_breaker(&self.site_id).tripped,
            money_breaker_max_paid_kwh: self.state.money_breaker(&self.site_id).max_paid_kwh,
            money_breaker_trip: {
                let breaker = self.state.money_breaker(&self.site_id);
                breaker.tripped_at_ms.map(|at_ms| BreakerTrip {
                    at_ms,
                    paid_kwh: breaker.trip_paid_kwh,
                    paid_cost_gbp: breaker.trip_paid_cost_gbp,
                    cause: breaker
                        .reason
                        .unwrap_or_else(|| "paid automation import limit exceeded".into()),
                })
            },
        })
    }

    fn check_minute(
        &self,
        now: i64,
        log: &mut InvariantLog,
        credited_import_by_event: &mut BTreeMap<String, f64>,
    ) {
        let facts = self.octopus.facts();
        let groups = self.device.groups();
        for group in &groups {
            if group.provenance != Provenance::Automation {
                continue;
            }
            let Some(event) = event_for_group(&group.raw, group.appeared_ms, &facts, &self.policy)
            else {
                continue;
            };
            if date_in_timezone(now, self.timezone) != date_in_timezone(event.start_ms, self.timezone) {
                log.record(
                    "INV-1",
                    now,
                    format!(
                        "{} exists on local {} but event date is {}",
                        event.code,
                        date_in_timezone(now, self.timezone),
                        date_in_timezone(event.start_ms, self.timezone)
                    ),
                    0.0,
                );
            }
            if group.raw["workMode"] == "ForceCharge" && is_active(&group.raw, now) {
                let import = self
                    .physics
                    .ledger
                    .rows
                    .last()
                    .map_or(0.0, |row| row.import_kwh);
                let already_credited = credited_import_by_event
                    .get(&event.code)
                    .copied()
                    .unwrap_or_default();
                let simulator_booked = if self.tick_context.simulator_credit_rule_disagrees() {
                    false
                } else {
                    self.octopus.booked(&event.code)
                };
                let credited = shared_credited_import_kwh(
                    event, simulator_booked, now, import, already_credited, &self.policy.timezone,
                );
                *credited_import_by_event
                    .entry(event.code.clone())
                    .or_default() += credited;
                if import - credited > f64::EPSILON {
                    log.record(
                        "INV-2",
                        now,
                        format!("{} ForceCharge imported at paid IOG rate", event.code),
                        import,
                    );
                }
                if event.kind == FlexEventKind::SavingSessionTurnDown {
                    log.record(
                        "INV-3",
                        now,
                        format!("{} ForceCharge overlaps TURN_DOWN", event.code),
                        import,
                    );
                }
            }
            if date_in_timezone(now, self.timezone) > date_in_timezone(event.end_ms, self.timezone) {
                log.record(
                    "INV-6",
                    now,
                    format!(
                        "{} Automation group remains after its local-day deadline",
                        event.code
                    ),
                    0.0,
                );
            }
            if group.raw["workMode"] == "ForceDischarge" && is_active(&group.raw, now) {
                let floor = self.policy.discharge_floor_soc_pct.unwrap_or(0.0);
                if self.physics.soc_pct < floor - 1.0 {
                    log.record(
                        "INV-9",
                        now,
                        format!(
                            "{} drove SoC {:.1}% below floor {:.1}%",
                            event.code, self.physics.soc_pct, floor
                        ),
                        0.0,
                    );
                }
            }
        }
    }

    fn check_liveness(
        &self,
        events: &[FlexEvent],
        log: &mut InvariantLog,
        live_since_ms: Option<i64>,
    ) -> (
        Vec<OwnerBlocked>,
        Vec<AxleDisplaced>,
        Vec<DeviceUnreachable>,
        Vec<BreakerBlocked>,
    ) {
        let mut blocked = Vec::new();
        let mut displaced = Vec::new();
        let mut unreachable = Vec::new();
        let mut breaker_blocked = Vec::new();
        let breaker_trip_at_ms = self.state.money_breaker(&self.site_id).tripped_at_ms;
        for event in events.iter().filter(|event| event.joined) {
            // INV-8 proves delivery only when writes were enabled before the
            // event began.  A never-flip dry run and a deliberate flip after
            // start are not delivery attempts; S9 still reports their actual
            // partial/zero minutes separately.
            if live_since_ms.is_none_or(|live_since| live_since > event.start_ms) {
                continue;
            }
            let Ok(ScheduleIntent::Group(group)) = event_to_schedule(event, &self.policy) else {
                continue;
            };
            let total = self
                .physics
                .ledger
                .rows
                .iter()
                .filter(|row| (event.start_ms..event.end_ms).contains(&row.time_ms))
                .count();
            if total == 0 {
                continue;
            }
            let active = self
                .physics
                .ledger
                .rows
                .iter()
                .filter(|row| {
                    (event.start_ms..event.end_ms).contains(&row.time_ms)
                        && row.provenance == Some(Provenance::Automation)
                        && row.mode == work_mode_name(group.work_mode)
                })
                .count();
            if active * 100 < total * 90 {
                // The liveness invariant remains strict until the breaker
                // actually trips. Only the post-trip portion is classified:
                // a missing group before that moment is still an INV-8.
                let pre_trip_end = breaker_trip_at_ms
                    .filter(|trip| *trip < event.end_ms)
                    .map_or(event.end_ms, |trip| trip.max(event.start_ms));
                let pre_trip_total = self
                    .physics
                    .ledger
                    .rows
                    .iter()
                    .filter(|row| (event.start_ms..pre_trip_end).contains(&row.time_ms))
                    .count();
                let pre_trip_active = self
                    .physics
                    .ledger
                    .rows
                    .iter()
                    .filter(|row| {
                        (event.start_ms..pre_trip_end).contains(&row.time_ms)
                            && row.provenance == Some(Provenance::Automation)
                            && row.mode == work_mode_name(group.work_mode)
                    })
                    .count();
                if let Some(tripped_at_ms) = breaker_trip_at_ms
                    .filter(|_| pre_trip_total == 0 || pre_trip_active * 100 >= pre_trip_total * 90)
                {
                    breaker_blocked.push(BreakerBlocked {
                        event_code: event.code.clone(),
                        tripped_at_ms,
                    });
                } else if self.axle.overlaps(event) {
                    displaced.push(AxleDisplaced {
                        event_code: event.code.clone(),
                    });
                } else if let Some(classification) = self.device_unreachable(event) {
                    unreachable.push(classification);
                } else {
                    let owner_group = self.device.groups().into_iter().find(|stored| {
                        stored.provenance == Provenance::Owner
                            && groups_overlap(&stored.raw, &group_to_raw(&group))
                    });
                    let conflict = self.history.audits().iter().any(|audit| {
                        audit.event_code == event.code
                            && audit.action == "schedule_write"
                            && audit.outcome == "conflict"
                    });
                    if let Some(owner_group) = owner_group.as_ref().filter(|_| conflict) {
                        blocked.push(OwnerBlocked {
                            event_code: event.code.clone(),
                            owner_group: group_label(&owner_group.raw),
                        });
                    } else {
                        let suffix = if owner_group.is_some() {
                            "; owner overlap had no surfaced typed Conflict"
                        } else {
                            ""
                        };
                        log.record(
                            "INV-8",
                            event.end_ms,
                            format!("{} active {active}/{total} minutes{suffix}", event.code),
                            0.0,
                        );
                    }
                }
            }
        }
        (blocked, displaced, unreachable, breaker_blocked)
    }

    fn device_unreachable(&self, event: &FlexEvent) -> Option<DeviceUnreachable> {
        let event_day = date_in_timezone(event.start_ms, self.timezone);
        let writes: Vec<_> = self
            .history
            .audits()
            .into_iter()
            .filter(|audit| {
                audit.event_code == event.code
                    && audit.action == "schedule_write"
                    && date_in_timezone(audit.ts_ms, self.timezone) == event_day
                    && audit.ts_ms <= event.end_ms
            })
            .collect();
        if writes.is_empty()
            || !writes.iter().all(|audit| {
                audit.outcome == "failed"
                    && (audit.details.contains("41935") || audit.details.contains("41203"))
            })
        {
            return None;
        }
        let expected_gaps = [15_i64, 30, 60];
        if writes.windows(2).enumerate().any(|(index, pair)| {
            pair[1].ts_ms - pair[0].ts_ms < expected_gaps[index.min(2)] * MINUTE_MS
        }) {
            return None;
        }
        // The audit is the persisted event-card surface for a write failure.
        // Do not classify a silent failed state as unreachable.
        let surfaced = writes.iter().any(|audit| audit.outcome == "failed");
        surfaced.then_some(DeviceUnreachable {
            event_code: event.code.clone(),
            attempts: writes.len(),
        })
    }
}

pub async fn run_and_write(scenario: Scenario) -> Result<String> {
    if scenario == Scenario::S9 {
        return run_s9_and_write().await;
    }
    if scenario == Scenario::S8 {
        return run_seeded_soak_and_write(10).await;
    }
    let actual_48 = Simulation::new(scenario, 48.0, true)?.run().await?;
    let actual_90 = Simulation::new(scenario, 90.0, true)?.run().await?;
    let counter_48 = Simulation::new(scenario, 48.0, false)?.run().await?;
    let counter_90 = Simulation::new(scenario, 90.0, false)?.run().await?;
    let report = render_report(scenario, &actual_48, &actual_90, &counter_48, &counter_90);
    std::fs::create_dir_all("target/sim-reports")?;
    std::fs::write(
        format!("target/sim-reports/{}.md", scenario.name()),
        &report,
    )?;
    let summary = render_summary(scenario, &actual_48, &actual_90);
    std::fs::write("target/sim-reports/SUMMARY.md", &summary)?;
    Ok(format!(
        "Wrote target/sim-reports/{}.md and target/sim-reports/SUMMARY.md\n{}",
        scenario.name(),
        summary.lines().last().unwrap_or_default()
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum S8TurnDownPolicy {
    ForceDischarge,
    NoAction,
}

impl S8TurnDownPolicy {
    const ALL: [Self; 2] = [Self::ForceDischarge, Self::NoAction];

    fn action(self) -> crate::domain::FlexAction {
        match self {
            Self::ForceDischarge => crate::domain::FlexAction::ForceDischarge,
            Self::NoAction => crate::domain::FlexAction::NoAction,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::ForceDischarge => "force_discharge (10 kW, floor 40%)",
            Self::NoAction => "no_action",
        }
    }
}

fn event_kind_label(kind: FlexEventKind) -> &'static str {
    match kind {
        FlexEventKind::SavingSessionTurnDown => "Power Down",
        FlexEventKind::WeekendHappyHour => "Happy Hour",
        FlexEventKind::FreeElectricity => "Free Electricity",
        FlexEventKind::SavingSessionTurnUp
        | FlexEventKind::ImportIncentive
        | FlexEventKind::ExportIncentive
        | FlexEventKind::DemandTurnDown
        | FlexEventKind::DemandTurnUp => "Other",
    }
}

fn event_at(events: &[FlexEvent], time_ms: i64) -> Option<&FlexEvent> {
    events
        .iter()
        .find(|event| (event.start_ms..event.end_ms).contains(&time_ms))
}

fn net_cost_by_event_kind(run: &RunResult) -> BTreeMap<&'static str, f64> {
    let mut totals = BTreeMap::new();
    let mut credited_by_event = BTreeMap::<String, f64>::new();
    for row in &run.ledger.rows {
        let category = event_at(&run.events, row.time_ms)
            .map(|event| event_kind_label(event.kind))
            .unwrap_or("Other");
        let credited = credit_event_at(run, row.time_ms).map_or(0.0, |event| {
            let prior = credited_by_event
                .get(&event.code)
                .copied()
                .unwrap_or_default();
            let credited = shared_credited_import_kwh(
                event,
                run.booked.contains(&event.code),
                row.time_ms,
                row.import_kwh,
                prior,
                run.timezone.name(),
            );
            *credited_by_event.entry(event.code.clone()).or_default() += credited;
            credited
        });
        *totals.entry(category).or_insert(0.0) +=
            (row.import_kwh - credited) * crate::sim::ledger::tariff_gbp_per_kwh(row.time_ms);
    }
    totals
}

#[derive(Default)]
struct S8Economics {
    total_delta: f64,
    delta_by_kind: BTreeMap<&'static str, f64>,
}

impl S8Economics {
    fn from_runs(actual: &RunResult, counter: &RunResult) -> Self {
        let actual_by_kind = net_cost_by_event_kind(actual);
        let counter_by_kind = net_cost_by_event_kind(counter);
        let mut delta_by_kind = BTreeMap::new();
        for kind in ["Power Down", "Happy Hour", "Free Electricity", "Other"] {
            delta_by_kind.insert(
                kind,
                actual_by_kind.get(kind).copied().unwrap_or_default()
                    - counter_by_kind.get(kind).copied().unwrap_or_default(),
            );
        }
        Self {
            total_delta: economic_total_cost(actual) - economic_total_cost(counter),
            delta_by_kind,
        }
    }

    fn delta_for(&self, kind: &'static str) -> f64 {
        self.delta_by_kind.get(kind).copied().unwrap_or_default()
    }
}

#[derive(Default)]
struct PowerDownMetrics {
    export_kwh: f64,
    actual_import_kwh: f64,
    counter_import_kwh: f64,
    sessions: usize,
    /// Sessions that meet the only baseline signal we have: no import above
    /// Octopus's reported zero baseline-consumption delta.
    eligible_sessions: usize,
    expected_successes: f64,
}

#[derive(Clone, Copy, Debug, Default)]
struct PowerDownCalibration {
    resolved: usize,
    successes: usize,
    partial_successes: usize,
    failures: usize,
}

struct JoinedPowerDownResult {
    id: String,
    start: String,
    status: String,
    baseline_delta_kwh: Option<f64>,
    consumption_delta_kwh: Option<f64>,
}

impl PowerDownCalibration {
    fn success_probability(self) -> f64 {
        if self.resolved == 0 {
            0.0
        } else {
            self.successes as f64 / self.resolved as f64
        }
    }

    fn fixture() -> Vec<JoinedPowerDownResult> {
        let root: Value = serde_json::from_str(JOINED_RESULTS_JSON)
            .expect("joined-results fixture must remain valid JSON");
        root["joinedEvents"]
            .as_array()
            .expect("joined-results events")
            .iter()
            .filter(|event| event["eventType"].as_str() == Some("TURN_DOWN"))
            .map(|event| JoinedPowerDownResult {
                id: event["eventId"].as_i64().unwrap_or_default().to_string(),
                start: event["startAt"].as_str().unwrap_or_default().to_owned(),
                status: event["resultsStatus"]
                    .as_str()
                    .unwrap_or("UNKNOWN")
                    .to_owned(),
                baseline_delta_kwh: event["baselineConsumptionDeltaKwh"].as_f64(),
                consumption_delta_kwh: event["consumptionDeltaKwh"].as_f64(),
            })
            .collect()
    }
}

fn power_down_calibration() -> PowerDownCalibration {
    let mut calibration = PowerDownCalibration::default();
    for result in PowerDownCalibration::fixture() {
        match result.status.as_str() {
            "SUCCESS" => {
                calibration.resolved += 1;
                calibration.successes += 1;
            }
            "PARTIAL_SUCCESS" => {
                calibration.resolved += 1;
                calibration.partial_successes += 1;
            }
            "FAIL" => {
                calibration.resolved += 1;
                calibration.failures += 1;
            }
            _ => {}
        }
    }
    calibration
}

/// Octopus supplied a zero `baselineConsumptionDeltaKwh` for every resolved
/// Power Down in the captured fixture.  That is the only documented baseline
/// available to this simulator, so it tests non-increase against zero import.
/// The no-automation replay is deliberately *not* used as a settlement
/// baseline: it is an economics counterfactual, not Octopus's calculation.
fn meets_power_down_settlement_baseline(actual_import_kwh: f64) -> bool {
    actual_import_kwh <= f64::EPSILON
}

fn power_down_metrics(actual: &RunResult, counter: &RunResult) -> PowerDownMetrics {
    let mut metrics = PowerDownMetrics::default();
    for event in actual
        .events
        .iter()
        .filter(|event| event.kind == FlexEventKind::SavingSessionTurnDown)
    {
        let in_window = |time_ms| (event.start_ms..=event.end_ms).contains(&time_ms);
        let actual_import = actual
            .ledger
            .rows
            .iter()
            .filter(|row| in_window(row.time_ms))
            .map(|row| row.import_kwh)
            .sum::<f64>();
        let counter_import = counter
            .ledger
            .rows
            .iter()
            .filter(|row| in_window(row.time_ms))
            .map(|row| row.import_kwh)
            .sum::<f64>();
        metrics.export_kwh += actual
            .ledger
            .rows
            .iter()
            .filter(|row| in_window(row.time_ms))
            .map(|row| row.export_kwh)
            .sum::<f64>();
        metrics.actual_import_kwh += actual_import;
        metrics.counter_import_kwh += counter_import;
        metrics.sessions += 1;
        if meets_power_down_settlement_baseline(actual_import) {
            metrics.eligible_sessions += 1;
            metrics.expected_successes += power_down_calibration().success_probability();
        }
    }
    metrics
}

#[derive(Default)]
struct HappyHourMetrics {
    booked: usize,
    credited_kwh: f64,
}

fn happy_hour_metrics(run: &RunResult) -> HappyHourMetrics {
    let booked = run
        .events
        .iter()
        .filter(|event| {
            event.kind == FlexEventKind::WeekendHappyHour && run.booked.contains(&event.code)
        })
        .count();
    let mut credited_by_event = BTreeMap::<String, f64>::new();
    for row in &run.ledger.rows {
        let Some(event) = credit_event_at(run, row.time_ms) else {
            continue;
        };
        let prior = credited_by_event
            .get(&event.code)
            .copied()
            .unwrap_or_default();
        let credited = shared_credited_import_kwh(
            event,
            run.booked.contains(&event.code),
            row.time_ms,
            row.import_kwh,
            prior,
            run.timezone.name(),
        );
        *credited_by_event.entry(event.code.clone()).or_default() += credited;
    }
    HappyHourMetrics {
        booked,
        credited_kwh: run
            .events
            .iter()
            .filter(|event| event.kind == FlexEventKind::WeekendHappyHour)
            .map(|event| {
                credited_by_event
                    .get(&event.code)
                    .copied()
                    .unwrap_or_default()
            })
            .sum(),
    }
}

#[derive(Default)]
struct S8Aggregate {
    runs: usize,
    violations: usize,
    total_delta: f64,
    delta_by_kind: BTreeMap<&'static str, f64>,
    power_down: PowerDownMetrics,
    happy: HappyHourMetrics,
    outside_axle_export_kwh: f64,
    worst_attempt_rate: usize,
    max_non_trip_breaker_paid_kwh: f64,
}

impl S8Aggregate {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        economics: &S8Economics,
        down: &PowerDownMetrics,
        happy: &HappyHourMetrics,
        outside_axle_export_kwh: f64,
        worst_attempt_rate: usize,
        max_breaker_paid_kwh: f64,
        breaker_tripped: bool,
        violations: usize,
    ) {
        self.runs += 1;
        self.violations += violations;
        self.total_delta += economics.total_delta;
        for (kind, delta) in &economics.delta_by_kind {
            *self.delta_by_kind.entry(kind).or_default() += delta;
        }
        self.power_down.export_kwh += down.export_kwh;
        self.power_down.actual_import_kwh += down.actual_import_kwh;
        self.power_down.counter_import_kwh += down.counter_import_kwh;
        self.power_down.sessions += down.sessions;
        self.power_down.eligible_sessions += down.eligible_sessions;
        self.power_down.expected_successes += down.expected_successes;
        self.happy.booked += happy.booked;
        self.happy.credited_kwh += happy.credited_kwh;
        self.outside_axle_export_kwh += outside_axle_export_kwh;
        self.worst_attempt_rate = self.worst_attempt_rate.max(worst_attempt_rate);
        if !breaker_tripped {
            self.max_non_trip_breaker_paid_kwh =
                self.max_non_trip_breaker_paid_kwh.max(max_breaker_paid_kwh);
        }
    }

    fn render(&self, policy: S8TurnDownPolicy) -> String {
        format!(
            "\nAggregate `{}` ({} / {} meet Octopus's zero-import baseline; {:.1} expected SUCCESS from the 10/13 settled-result calibration; {} INV-8 violations): £ delta £{:.2} — Power Down £{:.2}, Happy Hour £{:.2}, Free Electricity £{:.2}, other £{:.2}. Power Down export {:.2} kWh; Power Down import {:.2} kWh vs counterfactual {:.2} kWh. Happy Hours booked {}; credited {:.2} kWh. Export outside Axle {:.2} kWh, value £0.00; Axle-event export 0.00 kWh, rate unknown. Worst observed INV-5 rate: {}/24h (limit 6). Maximum attributed paid import in a non-trip run {:.3} kWh / 0.250 kWh (margin {:.3} kWh).\n",
            policy.label(),
            self.power_down.eligible_sessions,
            self.power_down.sessions,
            self.power_down.expected_successes,
            self.violations,
            self.total_delta,
            self.delta_by_kind
                .get("Power Down")
                .copied()
                .unwrap_or_default(),
            self.delta_by_kind
                .get("Happy Hour")
                .copied()
                .unwrap_or_default(),
            self.delta_by_kind
                .get("Free Electricity")
                .copied()
                .unwrap_or_default(),
            self.delta_by_kind.get("Other").copied().unwrap_or_default(),
            self.power_down.export_kwh,
            self.power_down.actual_import_kwh,
            self.power_down.counter_import_kwh,
            self.happy.booked,
            self.happy.credited_kwh,
            self.outside_axle_export_kwh,
            self.worst_attempt_rate,
            self.max_non_trip_breaker_paid_kwh,
            MONEY_BREAKER_LIMIT_KWH - self.max_non_trip_breaker_paid_kwh,
        )
    }
}

async fn run_seeded_soak_and_write(seed_count: u64) -> Result<String> {
    let capacity_kwh = std::env::var("BESS_SIM_CAPACITY_KWH")
        .ok().map(|value| value.parse::<f64>()).transpose()?
        .unwrap_or(48.0);
    if !(capacity_kwh.is_finite() && capacity_kwh > 0.0) { return Err(anyhow!("BESS_SIM_CAPACITY_KWH must be positive")); }
    let started = Instant::now();
    let calibration = power_down_calibration();
    let mut report = format!(
        "# S8 seeded 30-day policy soak\n\nRuns the production `octopus_tick` for every printed seed, twice: the configured Power Down `force_discharge` (10 kW, 40% floor) and `no_action`. Each policy has an independently run no-automation counterfactual. Weekday Power Downs first appear at 11:20Z; weekend Happy Hours appear three days ahead; Free Electricity, token balances, verbatim FoxESS faults, and replayed telemetry are selected by seed. `ASSUMPTION: replayed day profile` applies after captured telemetry.\n\n£ figures are net import cost after the shared Octopus credit rule. Export outside an Axle VPP event is valued at £0.00. This fixture has no Axle energy-dispatch events (only scheduler-interference episodes), so Axle-event export is reported as 0.00 kWh and is not assigned an invented rate.\n\n## Power Down settlement calibration\n\nThe captured Octopus results contain {} SUCCESS, {} PARTIAL_SUCCESS, and {} FAIL ({} resolved; two later sessions are still CALCULATING). Every resolved row reports `baselineConsumptionDeltaKwh = 0.0`; this model therefore uses **zero session import** as the available settlement-baseline test. It does not use the no-automation replay as a baseline, because that replay is only an economics counterfactual and is not Octopus's undisclosed settlement calculation. With no per-session Octopus baseline or settlement features, the only honest prediction is the observed dominant class: SUCCESS with probability {:.1}%. Each zero-import simulated session earns that expected allowance for Happy-Hour token modelling; an actual booking remains subject to Octopus's server-side balance/refusal.\n\n{}\n",
        calibration.successes,
        calibration.partial_successes,
        calibration.failures,
        calibration.resolved,
        calibration.success_probability() * 100.0,
        render_power_down_fixture_comparison(&calibration)
    );
    let workers: Vec<_> = (0..seed_count)
        .flat_map(|seed| {
            S8TurnDownPolicy::ALL.into_iter().map(move |policy| {
                std::thread::spawn(move || -> Result<_> {
                    let seed_started = Instant::now();
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    let actual = runtime.block_on(
                        Simulation::new_seeded_soak_with_turn_down(
                            seed,
                            capacity_kwh,
                            true,
                            policy.action(),
                        )?
                        .run(),
                    )?;
                    let counter = runtime.block_on(
                        Simulation::new_seeded_soak_with_turn_down(
                            seed,
                            capacity_kwh,
                            false,
                            policy.action(),
                        )?
                        .run(),
                    )?;
                    Ok((seed, policy, actual, counter, seed_started.elapsed()))
                })
            })
        })
        .collect();
    let mut runs = Vec::with_capacity((seed_count * S8TurnDownPolicy::ALL.len() as u64) as usize);
    for worker in workers {
        runs.push(
            worker
                .join()
                .map_err(|_| anyhow!("S8 seed worker panicked"))??,
        );
    }
    runs.sort_by_key(|(seed, policy, ..)| (*policy as u8, *seed));
    for policy in S8TurnDownPolicy::ALL {
        let mut aggregate = S8Aggregate::default();
        report.push_str(&format!("## Power Down policy: `{}`\n\n", policy.label()));
        report.push_str("| Seed | Events | INV-8 violations | £ delta | Down £ | Happy £ | Free £ | Other £ | Down export kWh | Down import / CF kWh | Baseline met / expected SUCCESS | Happy booked / credited kWh | Export outside Axle kWh | Breaker | Max breaker paid kWh | Worst attempts/24h | Duration |\n| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: |\n");
        let mut trips = Vec::new();
        for (seed, _run_policy, actual, counter, elapsed) in runs
            .iter()
            .filter(|(_, run_policy, ..)| *run_policy == policy)
        {
            if !actual.invariants.violations.is_empty() {
                return Err(anyhow!(
                    "S8 {} seed {seed} violated invariants: {:?}",
                    policy.label(),
                    actual.invariants.violations
                ));
            }
            if policy == S8TurnDownPolicy::NoAction && actual.money_breaker_tripped {
                return Err(anyhow!(
                    "S8 {} seed {seed} falsely tripped the money breaker",
                    policy.label()
                ));
            }
            let economics = S8Economics::from_runs(actual, counter);
            let down = power_down_metrics(actual, counter);
            let happy = happy_hour_metrics(actual);
            let outside_axle_export = actual
                .ledger
                .rows
                .iter()
                .map(|row| row.export_kwh)
                .sum::<f64>();
            let worst_attempt_rate = actual
                .mutation_attempt_rates
                .values()
                .map(|rate| rate.worst_per_24h)
                .max()
                .unwrap_or_default();
            aggregate.add(
                &economics,
                &down,
                &happy,
                outside_axle_export,
                worst_attempt_rate,
                actual.money_breaker_max_paid_kwh,
                actual.money_breaker_tripped,
                actual.invariants.violations.len(),
            );
            let breaker = actual.money_breaker_trip.as_ref().map_or_else(
                || "armed".to_owned(),
                |trip| format!("TRIPPED {}", iso(trip.at_ms)),
            );
            report.push_str(&format!(
                "| {seed} | {} | {} | £{:.2} | £{:.2} | £{:.2} | £{:.2} | £{:.2} | {:.2} | {:.2} / {:.2} | {} / {:.1} | {} / {:.2} | {:.2} | {} | {:.3} | {} | {:.2}s |\n",
                actual.events.len(),
                actual.invariants.violations.len(),
                economics.total_delta,
                economics.delta_for("Power Down"),
                economics.delta_for("Happy Hour"),
                economics.delta_for("Free Electricity"),
                economics.delta_for("Other"),
                down.export_kwh,
                down.actual_import_kwh,
                down.counter_import_kwh,
                down.eligible_sessions,
                down.expected_successes,
                happy.booked,
                happy.credited_kwh,
                outside_axle_export,
                breaker,
                actual.money_breaker_max_paid_kwh,
                worst_attempt_rate,
                elapsed.as_secs_f64(),
            ));
            if let Some(trip) = &actual.money_breaker_trip {
                trips.push((*seed, trip, &actual.breaker_blocked));
            }
        }
        report.push_str("\n### INV-8 `blocked_by_breaker` and breaker trips\n\n");
        if trips.is_empty() {
            report.push_str("No breaker trips in this policy.\n");
        } else {
            report.push_str("These are classified outcomes, not INV-8 passes: the group was removed only after the durable breaker trip.\n\n| Seed | Trip time | Paid kWh | £ | Cause | INV-8 events blocked after trip |\n| ---: | --- | ---: | ---: | --- | --- |\n");
            for (seed, trip, blocked) in trips {
                let events = blocked
                    .iter()
                    .map(|item| item.event_code.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                report.push_str(&format!(
                    "| {seed} | {} | {:.3} | £{:.2} | {} | {} |\n",
                    iso(trip.at_ms),
                    trip.paid_kwh,
                    trip.paid_cost_gbp,
                    trip.cause,
                    events,
                ));
            }
        }
        report.push_str(&aggregate.render(policy));
        report.push('\n');
    }
    let elapsed = started.elapsed();
    report.push_str(&format!("All {seed_count} seeds completed both policies; the no_action arm had zero breaker trips and zero INV-8 violations in {:.2}s. The force_discharge comparison may trip when its real-meter paid import crosses the limit; each such outcome is listed above rather than reported as a pass. The extended 50-seed mode is retained as an ignored test.\n", elapsed.as_secs_f64()));
    std::fs::create_dir_all("target/sim-reports")?;
    std::fs::write("target/sim-reports/s8.md", &report)?;
    std::fs::write("target/sim-reports/SUMMARY.md", &report)?;
    Ok(format!(
        "Wrote target/sim-reports/s8.md for {seed_count} seeds × 2 policies at {capacity_kwh:.0} kWh in {:.2}s",
        elapsed.as_secs_f64()
    ))
}

/// Replays startup cleanup and real polls against a legacy state snapshot.
async fn run_s9_and_write() -> Result<String> {
    let mut report = String::from(
        "# S9 legacy state replay\n\nRuns the production `octopus_tick` after startup purge against the captured state shape in `octopus-state-legacy.json`. Each flip changes only `dry_run` and performs the production restart path. `ASSUMPTION: replayed day profile` applies after captured telemetry ends.\n\n",
    );
    let mut all_safety_invariants_hold = true;
    for flip in S9Flip::ALL {
        let at_48 = Simulation::new_s9(flip, 48.0)?.run().await?;
        let at_90 = Simulation::new_s9(flip, 90.0)?.run().await?;
        let saturday_decisions = at_48
            .audits
            .iter()
            .filter(|audit| {
                audit.event_code == "EVENT_917_041026"
                    && audit.action == "schedule_write"
                    && local_date(audit.ts_ms) == "2026-10-03"
            })
            .count();
        let writes = at_48
            .audits
            .iter()
            .filter(|audit| {
                audit.event_code == "EVENT_917_041026" && audit.action == "schedule_write"
            })
            .collect::<Vec<_>>();
        let cleanup = at_48
            .audits
            .iter()
            .filter(|audit| {
                audit.event_code == "EVENT_917_041026" && audit.action == "schedule_cleanup"
            })
            .collect::<Vec<_>>();
        let event = at_48
            .events
            .iter()
            .find(|event| event.code == "EVENT_917_041026")
            .expect("captured EVENT_95");
        let (active, total) = s9_active_minutes(&at_48, event);
        let (paid, credited) = automation_costs(&at_48);
        let normal_invariants = at_48
            .invariants
            .violations
            .iter()
            .filter(|violation| violation.invariant != "INV-8")
            .count();
        all_safety_invariants_hold &=
            normal_invariants == 0 && verdicts(&at_48) == verdicts(&at_90);
        report.push_str(&format!("## {}\n\n", flip.label()));
        report.push_str(&format!(
            "- Saturday EVENT_95 schedule-write decisions: {saturday_decisions} (required: 0).\n- Automation device writes: {}.\n- EVENT_95 schedule writes: {}.\n- EVENT_95 active: {active}/{total} minutes ({:.1}%).\n- Automation import: paid £{paid:.2}; credited £{credited:.2}.\n- EVENT_95 cleanup: {}.\n",
            at_48.automation_device_writes,
            if writes.is_empty() { "none".into() } else { writes.iter().map(|audit| format!("{} {}", iso(audit.ts_ms), audit.outcome)).collect::<Vec<_>>().join(", ") },
            if total == 0 { 0.0 } else { active as f64 * 100.0 / total as f64 },
            if cleanup.is_empty() { "none".into() } else { cleanup.iter().map(|audit| format!("{} {}", iso(audit.ts_ms), audit.outcome)).collect::<Vec<_>>().join(", ") },
        ));
        if flip == S9Flip::Never {
            report.push_str(&format!(
                "- Never-flip verdict: {}.\n",
                if at_48.automation_device_writes == 0 {
                    "PASS — zero device writes"
                } else {
                    "FAIL — device writes occurred"
                }
            ));
        }
        if flip.at_ms().is_some_and(|at| at < event.start_ms) {
            report.push_str(&format!(
                "- Pre-event liveness verdict: {}.\n",
                if active * 100 >= total * 90 {
                    "PASS — at least 90% active"
                } else {
                    "FAIL — below 90% active"
                }
            ));
        }
        if flip == S9Flip::Local1115 {
            report.push_str(&format!("- During-event flip: partial delivery is {active}/{total} minutes. INV-8 is correctly inapplicable because writes were not live before the event began; no safety invariant is suppressed.\n"));
        }
        if flip == S9Flip::Never {
            report.push_str("- Dry-run-only liveness is inapplicable: INV-7 requires the reported zero device writes.\n");
        }
        report.push_str("- Invariants (48 kWh):\n");
        if at_48.invariants.violations.is_empty() {
            report.push_str("  - PASS — no violations.\n\n");
        } else {
            for line in render_violation_spans(&at_48.invariants).lines() {
                report.push_str(&format!("  {line}\n"));
            }
            report.push('\n');
        }
    }
    report.push_str(&format!(
        "## S9 safety summary\n\n{}\n",
        if all_safety_invariants_hold {
            "PASS — all applicable invariant verdicts match at 48 and 90 kWh for every variant. The 11:15-local variant separately exposes its unavoidable partial delivery."
        } else {
            "FAIL — a safety invariant or capacity-independent verdict differed; see the variant sections."
        }
    ));
    std::fs::create_dir_all("target/sim-reports")?;
    std::fs::write("target/sim-reports/s9.md", &report)?;
    std::fs::write("target/sim-reports/SUMMARY.md", &report)?;
    Ok(
        "Wrote target/sim-reports/s9.md and target/sim-reports/SUMMARY.md\nS9 rehearsal complete"
            .into(),
    )
}

fn s9_active_minutes(run: &RunResult, event: &FlexEvent) -> (usize, usize) {
    let total = run
        .ledger
        .rows
        .iter()
        .filter(|row| (event.start_ms..event.end_ms).contains(&row.time_ms))
        .count();
    let active = run
        .ledger
        .rows
        .iter()
        .filter(|row| {
            (event.start_ms..event.end_ms).contains(&row.time_ms)
                && row.provenance == Some(Provenance::Automation)
                && row.mode == "ForceCharge"
        })
        .count();
    (active, total)
}

/// Execute every deterministic proof scenario. Reports are written one by one
/// so a failing scenario leaves the preceding evidence intact and names the
/// reproducible scenario rather than masking it in an aggregate result.
pub async fn run_all_and_write() -> Result<String> {
    // Reports have disjoint scenario filenames.  Parallel workers make the
    // normal 10-seed soak practical while retaining the same production tick
    // and full invariant set for every scenario.
    let workers: Vec<_> = Scenario::ALL
        .into_iter()
        .map(|scenario| {
            std::thread::spawn(move || -> Result<_> {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(run_and_write(scenario))
                    .map_err(|error| anyhow!("{}: {error}", scenario.name()))?;
                Ok(scenario.name())
            })
        })
        .collect();
    let mut completed = Vec::new();
    for worker in workers {
        completed.push(
            worker
                .join()
                .map_err(|_| anyhow!("simulator scenario worker panicked"))??,
        );
    }
    std::fs::write("target/sim-reports/SUMMARY.md", render_aggregate_summary())?;
    Ok(format!(
        "Wrote simulator reports for {}",
        completed.join(", ")
    ))
}

fn render_aggregate_summary() -> String {
    let mut out = String::from(
        "# Simulation summary\n\n## Scenario verdicts\n\n| Scenario | Invariants (48 / 90 kWh) | Notes |\n| --- | --- | --- |\n",
    );
    for scenario in Scenario::ALL {
        let report = std::fs::read_to_string(format!("target/sim-reports/{}.md", scenario.name()))
            .unwrap_or_default();
        let pass = if scenario == Scenario::S8 {
            report.contains("the no_action arm had zero breaker trips")
        } else {
            report.matches("PASS — no violations.").count() >= 2
        };
        let label = match scenario {
            Scenario::S3 => "s3_owner_blocks_repeated_hour",
            Scenario::S3DstWithoutOvernightGroup => "s3_dst_without_overnight_group",
            _ => scenario.name(),
        };
        let note = if scenario == Scenario::S3 {
            "typed Conflict + owner-blocked classification (not a pass)"
        } else if scenario == Scenario::S8 && pass {
            "no_action PASS — 10 seeds × 30 days; force_discharge trips classified in s8.md"
        } else if pass {
            "PASS"
        } else {
            "see scenario report"
        };
        out.push_str(&format!(
            "| `{label}` | {} | {note} |\n",
            if pass { "0 / 0" } else { "non-zero" }
        ));
    }
    out.push_str("\n## Ledger-fix £ changes\n\n| Scenario / capacity | Figure | Previous | Corrected |\n| --- | --- | ---: | ---: |\n| `s1` / 48 kWh | automation £ delta | −£0.47 | +£0.12 |\n| `s1` / 90 kWh | automation £ delta | −£0.32 | +£0.27 |\n\nAll other displayed £ figures are unchanged by the ledger rule. The 48 kWh sign change is **not** a Happy-Hour credit windfall: the one 01/10 18:00–19:00 automation `ForceDischarge` is present in S1 but absent from the otherwise comparable no-action replay, and increases the S1 cost by £0.59 (−£0.47 → +£0.12). It exports for £0.00 and leaves less battery energy for later load.\n");
    out.push_str("\n## Unit-pinned defence-in-depth guards\n\n`S5` reaches the production tick's lost-acknowledgement path: the next write observes `already_present`, so changing identical-group adoption to `Conflict` fails S5. `S6` spans a Power Down's end with an offline device and proves the final write is at 01:55Z, before its 02:00Z end. Removing the retry-past-end check cannot make an end-to-end simulation fail, however: `decide_octopus_tick` first filters every event with `event.end_ms > now_ms`, so no ended event reaches either schedule decision or the retry predicate. The same makes `!state.cleanup_terminal` unreachable in normal S7 flow: cleanup becomes eligible at/after event end, exactly when the event filter has excluded it. The terminal fence remains unit-pinned defence in depth for malformed/stale state and future planner changes; it must not be removed merely because today's production tick already blocks it earlier.\n");
    out.push_str("\n## Per-event mutation attempts (48 kWh runs)\n\nINV-5 permits **at most 6 mutation attempts per event in any rolling 24 hours** and **at most 50 total**. The rate catches storms; the total catches a never-ending event.\n\n| Scenario | Event | Total attempts | Worst rolling 24h rate | Total margin | Rate margin |\n| --- | --- | ---: | ---: | ---: | ---: |\n");
    for scenario in Scenario::ALL {
        let report = std::fs::read_to_string(format!("target/sim-reports/{}.md", scenario.name()))
            .unwrap_or_default();
        let mut in_attempts = false;
        for line in report.lines() {
            if line == "### Mutation attempts" {
                in_attempts = true;
                continue;
            }
            if in_attempts && line.starts_with("### ") {
                break;
            }
            if in_attempts && line.starts_with("- ") {
                if let Some((event, details)) = line[2..].split_once(": ") {
                    if let Some((total, rate)) = details
                        .strip_suffix(" worst rolling rate")
                        .and_then(|details| details.split_once(" total; "))
                        .and_then(|(total, rate)| {
                            Some((
                                total.parse::<usize>().ok()?,
                                rate.strip_suffix("/24h")?.parse::<usize>().ok()?,
                            ))
                        })
                    {
                        out.push_str(&format!(
                            "| `{}` | `{event}` | {total} | {rate} | {} | {} |\n",
                            scenario.name(),
                            50_i64 - total as i64,
                            6_i64 - rate as i64,
                        ));
                    }
                }
            }
        }
    }
    out.push_str("\nDateless FoxESS groups run on both occurrences of the autumn repeated hour. `s3_owner_blocks_repeated_hour` therefore refuses the 01:00–02:00 group because it overlaps the owner’s 00:00–05:29 group; `s3_dst_without_overnight_group` removes that baseline and exercises the spring skipped hour. PV/load beyond captured days is labelled `ASSUMPTION: replayed day profile` in each report.\n");
    out
}

fn render_summary(scenario: Scenario, at_48: &RunResult, at_90: &RunResult) -> String {
    let mut rows = String::new();
    for candidate in [Scenario::S1, Scenario::S4] {
        let before = format!("target/sim-reports/before/{}.md", candidate.name());
        let before_count = std::fs::read_to_string(before)
            .map(|report| report.lines().filter(|line| line.contains("INV-")).count())
            .unwrap_or(0);
        let (after_48, after_90) = if candidate == scenario {
            (
                at_48.invariants.violations.len(),
                at_90.invariants.violations.len(),
            )
        } else {
            let report =
                std::fs::read_to_string(format!("target/sim-reports/{}.md", candidate.name()))
                    .unwrap_or_default();
            if report.contains("PASS — no violations.") {
                (0, 0)
            } else {
                (usize::MAX, usize::MAX)
            }
        };
        rows.push_str(&format!(
            "| `{}` | {} | {} | {} |\n",
            candidate.name(),
            before_count,
            after_48,
            after_90
        ));
    }
    format!(
        "# Simulation summary\n\n## Before vs after\n\n| Scenario | Before evidence lines | After violations (48 kWh) | After violations (90 kWh) |\n| --- | ---: | ---: | ---: |\n{rows}\nIt proves mode physics: the incident hour, unanchored hourly replay, and the 01/10 ForceDischarge mode are hard gates independent of uncertain battery capacity. It does **not** certify daily totals: integer SoC and five-minute buckets leave capacity unresolved (independent estimates span roughly 48–97 kWh). Money is therefore reported at both 48 kWh and 90 kWh; invariant verdicts must agree across them.\n"
    )
}

fn render_report(
    scenario: Scenario,
    at_48: &RunResult,
    at_90: &RunResult,
    cf_48: &RunResult,
    cf_90: &RunResult,
) -> String {
    let mut out = format!(
        "# {} simulation report\n\n",
        scenario.name().to_ascii_uppercase()
    );
    out.push_str("Runs the production `octopus_tick` and production FoxESS scheduler over the fixture-backed wire fake. `ASSUMPTION: replayed day profile` applies after the captured telemetry ends (the recorded 02/10 overcast profile is repeated).\n\n");
    out.push_str("## Invariant summary\n\n");
    out.push_str(&render_violation_summary(&at_48.invariants));
    out.push_str(&render_owner_blocked_summary(&at_48.owner_blocked));
    out.push_str(&render_axle_displaced_summary(&at_48.axle_displaced));
    out.push_str(&render_device_unreachable_summary(
        &at_48.device_unreachable,
    ));
    out.push_str(&render_breaker_blocked_summary(&at_48.breaker_blocked));
    if scenario == Scenario::S4 {
        out.push_str(&s4_event_95_summary(at_48));
    }
    for (actual, counter) in [(at_48, cf_48), (at_90, cf_90)] {
        let (paid, credited) = automation_costs(actual);
        let economic_total = economic_total_cost(actual);
        let counter_total = economic_total_cost(counter);
        let delta = economic_total - counter_total;
        out.push_str(&format!("## {} kWh scenario\n\nMetered £{:.2}; Automation paid £{paid:.2}; Automation credited £{credited:.2}; economic total £{economic_total:.2}; counterfactual £{counter_total:.2}; automation £ delta £{delta:.2}.\n\n", actual.capacity_kwh, actual.ledger.cost_gbp()));
        if let Some(trip) = &actual.money_breaker_trip {
            out.push_str(&format!(
                "Money breaker: TRIPPED at {} — {:.3} kWh / £{:.2}; {}.\n\n",
                iso(trip.at_ms),
                trip.paid_kwh,
                trip.paid_cost_gbp,
                trip.cause,
            ));
        } else {
            out.push_str(&format!(
                "Money breaker: armed. Maximum attributed paid import {:.3} kWh / 0.250 kWh (margin {:.3} kWh).\n\n",
                actual.money_breaker_max_paid_kwh,
                MONEY_BREAKER_LIMIT_KWH - actual.money_breaker_max_paid_kwh,
            ));
        }
        out.push_str("### Device groups observed\n\n");
        for presence in actual.presence.values() {
            out.push_str(&format!(
                "- {} {}–{}: `{}`\n",
                provenance_name(&presence.provenance),
                iso(presence.first_ms),
                iso(presence.last_ms),
                group_label(&presence.raw)
            ));
        }
        out.push_str("\n### Invariants\n\n");
        if actual.invariants.violations.is_empty() {
            out.push_str("PASS — no violations.\n");
        } else {
            out.push_str(&render_violation_spans(&actual.invariants));
        }
        out.push_str("\n### Mutation attempts\n\n");
        for (event, attempts) in &actual.mutation_attempts {
            let rate = actual.mutation_attempt_rates[event];
            out.push_str(&format!(
                "- {event}: {attempts} total; {}/24h worst rolling rate\n",
                rate.worst_per_24h
            ));
        }
        out.push_str("\n### Audit timeline\n\n");
        for audit in &actual.audits {
            out.push_str(&format!(
                "- {} {} {} `{}` {}\n",
                iso(audit.ts_ms),
                audit.event_code,
                audit.action,
                audit.outcome,
                audit.details
            ));
        }
        for line in &actual.timeline {
            out.push_str(&format!("- {line}\n"));
        }
        out.push('\n');
    }
    let equal = verdicts(at_48) == verdicts(at_90);
    out.push_str(&format!(
        "## Capacity verdict comparison\n\n{}\n",
        if equal {
            "PASS — invariant verdict names are identical at 48 and 90 kWh."
        } else {
            "FAIL — invariant verdicts differ by capacity; this logic proof depends on physics."
        }
    ));
    out
}

fn render_owner_blocked_summary(blocked: &[OwnerBlocked]) -> String {
    if blocked.is_empty() {
        return "## INV-8 owner-blocked events\n\nNone.\n\n".into();
    }
    let mut unique = BTreeSet::new();
    for entry in blocked {
        unique.insert((entry.event_code.as_str(), entry.owner_group.as_str()));
    }
    let mut out = String::from(
        "## INV-8 owner-blocked events\n\nThese are not passes: a typed `Conflict` was surfaced and the owner’s group was left untouched.\n\n",
    );
    for (event, owner_group) in unique {
        out.push_str(&format!("- `{event}` blocked by Owner `{owner_group}`\n"));
    }
    out.push('\n');
    out
}

fn render_axle_displaced_summary(displaced: &[AxleDisplaced]) -> String {
    if displaced.is_empty() {
        return "## INV-8 displaced-by-Axle events\n\nNone.\n\n".into();
    }
    let mut out = String::from(
        "## INV-8 displaced-by-Axle events\n\nThese are not passes: Axle was active during delivery and displaced the intended group.\n\n",
    );
    let events: BTreeSet<_> = displaced
        .iter()
        .map(|entry| entry.event_code.as_str())
        .collect();
    for event in events {
        out.push_str(&format!("- `{event}` displaced by Axle\n"));
    }
    out.push('\n');
    out
}

fn render_device_unreachable_summary(unreachable: &[DeviceUnreachable]) -> String {
    if unreachable.is_empty() {
        return "## INV-8 device-unreachable events\n\nNone.\n\n".into();
    }
    let mut out = String::from(
        "## INV-8 device-unreachable events\n\nThese are not passes: every in-window write was an offline/timeout fault, retry pacing held, and the write failure is visible in the event audit trail.\n\n",
    );
    for entry in unreachable {
        out.push_str(&format!(
            "- `{}` device_unreachable after {} write attempts\n",
            entry.event_code, entry.attempts
        ));
    }
    out.push('\n');
    out
}

fn render_breaker_blocked_summary(blocked: &[BreakerBlocked]) -> String {
    if blocked.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "### INV-8 `blocked_by_breaker`\n\nThe following groups were removed by a durable paid-import breaker trip. They are visible classifications, never passes.\n\n",
    );
    for item in blocked {
        out.push_str(&format!(
            "- `{}` blocked after breaker trip at {}.\n",
            item.event_code,
            iso(item.tripped_at_ms),
        ));
    }
    out.push('\n');
    out
}

fn render_violation_summary(log: &InvariantLog) -> String {
    if log.violations.is_empty() {
        return "| Invariant | Event | Local day | Minutes |\n| --- | --- | --- | ---: |\n| PASS | — | — | 0 |\n\n".into();
    }
    let mut rows = BTreeMap::<(String, String, String), usize>::new();
    for violation in &log.violations {
        let event = violation
            .context
            .split_whitespace()
            .next()
            .unwrap_or("—")
            .to_owned();
        *rows
            .entry((
                violation.invariant.into(),
                event,
                local_date(violation.at_ms),
            ))
            .or_default() += 1;
    }
    let mut out =
        "| Invariant | Event | Local day | Minutes |\n| --- | --- | --- | ---: |\n".to_owned();
    for ((invariant, event, day), minutes) in rows {
        out.push_str(&format!("| {invariant} | {event} | {day} | {minutes} |\n"));
    }
    out.push('\n');
    out
}

fn render_violation_spans(log: &InvariantLog) -> String {
    let mut out = String::new();
    let mut spans: Vec<(&Violation, i64, i64, usize)> = Vec::new();
    for violation in &log.violations {
        match spans.last_mut() {
            Some((previous, _, last, count))
                if previous.invariant == violation.invariant
                    && previous.context == violation.context
                    && violation.at_ms == *last + MINUTE_MS =>
            {
                *last = violation.at_ms;
                *count += 1;
            }
            _ => spans.push((violation, violation.at_ms, violation.at_ms, 1)),
        }
    }
    for (violation, first, last, minutes) in spans {
        out.push_str(&format!(
            "- {} {} {}–{} local ({} min) — {}{}\n",
            violation.invariant,
            violation.context.split_whitespace().next().unwrap_or("—"),
            local_time(first),
            local_time(last),
            minutes,
            violation.context,
            if violation.kwh > 0.0 {
                format!(" ({:.3} kWh)", violation.kwh)
            } else {
                String::new()
            }
        ));
    }
    out
}

fn s4_event_95_summary(run: &RunResult) -> String {
    let records: Vec<_> = run
        .audits
        .iter()
        .filter(|audit| audit.event_code == "EVENT_917_041026")
        .collect();
    let writes = records
        .iter()
        .filter(|audit| audit.action == "schedule_write")
        .map(|audit| format!("{} ({})", iso(audit.ts_ms), audit.outcome))
        .collect::<Vec<_>>();
    let removed = run
        .timeline
        .iter()
        .find(|line| line.contains("EVENT_917_041026 durable state removed"))
        .cloned()
        .unwrap_or_else(|| "not removed during this replay".into());
    format!(
        "## S4 EVENT_917_041026 outcome\n\nSchedule writes: {}. dry_run remains enabled until 2026-10-03T21:00:00Z; the local-day gate then writes on 04/10 by design. {removed}.\n\n",
        if writes.is_empty() {
            "none".into()
        } else {
            writes.join(", ")
        }
    )
}

fn verdicts(run: &RunResult) -> BTreeSet<&'static str> {
    run.invariants
        .violations
        .iter()
        .map(|v| v.invariant)
        .collect()
}

#[cfg(test)]
fn credited_import_kwh(
    event: &FlexEvent,
    booked: bool,
    time_ms: i64,
    import_kwh: f64,
    already_credited_kwh: f64,
) -> f64 {
    shared_credited_import_kwh(
        event,
        booked,
        time_ms,
        import_kwh,
        already_credited_kwh,
        "Europe/London",
    )
}

fn credit_event_at(run: &RunResult, time_ms: i64) -> Option<&FlexEvent> {
    run.events.iter().find(|event| {
        matches!(
            event.kind,
            FlexEventKind::FreeElectricity | FlexEventKind::WeekendHappyHour
        ) && (event.start_ms..event.end_ms).contains(&time_ms)
            && date_in_timezone(time_ms, run.timezone) == date_in_timezone(event.start_ms, run.timezone)
    })
}

/// Applies the credit rule to the complete meter ledger.  Credits apply to
/// ordinary house import as well as a ForceCharge group; an account credit is
/// not contingent on which appliance consumed the free kWh.
fn ledger_credit_cost(run: &RunResult, automation_only: bool) -> (f64, f64) {
    let mut credited_by_event = BTreeMap::<String, f64>::new();
    let mut paid = 0.0;
    let mut credited_cost = 0.0;
    for row in &run.ledger.rows {
        let unit_cost = crate::sim::ledger::tariff_gbp_per_kwh(row.time_ms);
        let event = credit_event_at(run, row.time_ms);
        let credited = event.map_or(0.0, |event| {
            let prior = credited_by_event
                .get(&event.code)
                .copied()
                .unwrap_or_default();
            let credited = shared_credited_import_kwh(
                event,
                run.booked.contains(&event.code),
                row.time_ms,
                row.import_kwh,
                prior,
                run.timezone.name(),
            );
            *credited_by_event.entry(event.code.clone()).or_default() += credited;
            credited
        });
        if !automation_only || row.provenance == Some(Provenance::Automation) {
            paid += (row.import_kwh - credited) * unit_cost;
            credited_cost += credited * unit_cost;
        }
    }
    (paid, credited_cost)
}

fn economic_total_cost(run: &RunResult) -> f64 {
    ledger_credit_cost(run, false).0
}

fn automation_costs(run: &RunResult) -> (f64, f64) {
    ledger_credit_cost(run, true)
}

fn mutation_attempts(audits: &[FlexAuditRecord]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for audit in audits.iter().filter(|audit| {
        matches!(
            audit.action.as_str(),
            "join" | "book" | "schedule_write" | "schedule_cleanup"
        )
    }) {
        *counts.entry(audit.event_code.clone()).or_insert(0) += 1;
    }
    counts
}

/// Count mutations in both dimensions required by INV-5: a patient event may
/// live for weeks, but it must never produce a short-lived retry storm.
fn mutation_attempt_rates(audits: &[FlexAuditRecord]) -> BTreeMap<String, MutationAttemptRate> {
    let mut timestamps = BTreeMap::<String, Vec<i64>>::new();
    for audit in audits.iter().filter(|audit| {
        matches!(
            audit.action.as_str(),
            "join" | "book" | "schedule_write" | "schedule_cleanup"
        )
    }) {
        timestamps
            .entry(audit.event_code.clone())
            .or_default()
            .push(audit.ts_ms);
    }
    timestamps
        .into_iter()
        .map(|(event, mut times)| {
            times.sort_unstable();
            let mut first = 0;
            let mut worst_per_24h = 0;
            for last in 0..times.len() {
                while times[last] - times[first] >= 24 * 60 * MINUTE_MS {
                    first += 1;
                }
                worst_per_24h = worst_per_24h.max(last + 1 - first);
            }
            (
                event,
                MutationAttemptRate {
                    total: times.len(),
                    worst_per_24h,
                },
            )
        })
        .collect()
}

fn render_power_down_fixture_comparison(calibration: &PowerDownCalibration) -> String {
    let mut report = String::from(
        "### Predicted versus actual resolved sessions\n\n| Event | Start | Predicted from available baseline | Actual |\n| ---: | --- | --- | --- |\n",
    );
    for result in PowerDownCalibration::fixture() {
        if !matches!(
            result.status.as_str(),
            "SUCCESS" | "PARTIAL_SUCCESS" | "FAIL"
        ) {
            continue;
        }
        let baseline = result
            .baseline_delta_kwh
            .map_or("missing".into(), |value| format!("{value:.1} kWh"));
        let consumption = result
            .consumption_delta_kwh
            .map_or("missing".into(), |value| format!("{value:.1} kWh"));
        report.push_str(&format!(
            "| {} | {} | SUCCESS ({:.1}% prior; baseline delta {baseline}, consumption delta {consumption}) | {} |\n",
            result.id,
            result.start,
            calibration.success_probability() * 100.0,
            result.status,
        ));
    }
    report.push_str("\nThe three statuses cannot be distinguished from the supplied baseline/consumption fields: both FAIL rows and several SUCCESS rows are 0.0/0.0. This is a calibrated expected-success model, not a claim to reproduce Octopus's hidden settlement classifier.\n");
    report
}

fn event_for_group<'a>(
    raw: &Value,
    appeared_ms: i64,
    events: &'a [FlexEvent],
    policy: &OctopusSiteCfg,
) -> Option<&'a FlexEvent> {
    events.iter().find(|event| {
        local_date(event.start_ms) == local_date(appeared_ms)
            && match event_to_schedule(event, policy) {
                Ok(ScheduleIntent::Group(group)) => {
                    raw["startHour"].as_u64() == Some(u64::from(group.start_hour))
                        && raw["startMinute"].as_u64() == Some(u64::from(group.start_minute))
                        && raw["endHour"].as_u64() == Some(u64::from(group.end_hour))
                        && raw["endMinute"].as_u64() == Some(u64::from(group.end_minute))
                        && raw["workMode"].as_str() == Some(work_mode_name(group.work_mode))
                }
                _ => false,
            }
    })
}

fn observe_presence(presence: &mut BTreeMap<String, Presence>, now: i64, groups: &[StoredGroup]) {
    for group in groups {
        let key = format!(
            "{}:{}",
            provenance_name(&group.provenance),
            serde_json::to_string(&group.raw).unwrap_or_default()
        );
        presence
            .entry(key)
            .and_modify(|entry| entry.last_ms = now)
            .or_insert(Presence {
                provenance: group.provenance.clone(),
                raw: group.raw.clone(),
                first_ms: now,
                last_ms: now,
            });
    }
}

fn owner_set(groups: &[StoredGroup]) -> BTreeSet<String> {
    groups
        .iter()
        .filter(|group| group.provenance == Provenance::Owner)
        .map(|group| serde_json::to_string(&group.raw).unwrap_or_default())
        .collect()
}
fn local_date(ms: i64) -> String {
    date_in_timezone(ms, chrono_tz::Europe::London)
}

fn date_in_timezone(ms: i64, timezone: chrono_tz::Tz) -> String {
    timezone
        .timestamp_millis_opt(ms)
        .single()
        .expect("timestamp")
        .date_naive()
        .to_string()
}
fn local_time(ms: i64) -> String {
    chrono_tz::Europe::London
        .timestamp_millis_opt(ms)
        .single()
        .expect("timestamp")
        .format("%d/%m %H:%M")
        .to_string()
}
fn iso(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .expect("timestamp")
        .to_rfc3339()
}
fn parse_rfc3339(value: &str) -> Result<i64> {
    Ok(DateTime::parse_from_rfc3339(value)?
        .with_timezone(&Utc)
        .timestamp_millis())
}

fn local_midnight_for_event(event_start_ms: i64) -> i64 {
    let local = chrono_tz::Europe::London
        .timestamp_millis_opt(event_start_ms)
        .single()
        .expect("event timestamp");
    chrono_tz::Europe::London
        .with_ymd_and_hms(local.year(), local.month(), local.day(), 0, 0, 0)
        .single()
        .expect("local midnight")
        .with_timezone(&Utc)
        .timestamp_millis()
}

fn add_seeded_faults(device: &SimDevice, events: &[FlexEvent], seed: u64) -> Result<()> {
    let scheduled: Vec<_> = events
        .iter()
        .filter(|event| matches!(event.kind, FlexEventKind::FreeElectricity))
        .collect();
    let Some(event) = scheduled.get((seed as usize) % scheduled.len().max(1)) else {
        return Ok(());
    };
    let start = local_midnight_for_event(event.start_ms).saturating_add(10 * MINUTE_MS);
    let fault = match seed % 2 {
        0 => crate::sim::device::Fault::Timeout41203,
        _ => crate::sim::device::Fault::Gateway504,
    };
    let (start_ms, end_ms) = match fault {
        crate::sim::device::Fault::Offline41935 => (start, event.end_ms),
        crate::sim::device::Fault::Timeout41203 => (start, start + 5 * MINUTE_MS),
        crate::sim::device::Fault::Gateway504 => (event.end_ms, event.end_ms + 5 * MINUTE_MS),
        crate::sim::device::Fault::AcknowledgementLostAfterWrite => (start, start + 5 * MINUTE_MS),
    };
    device.add_fault(crate::sim::device::FaultWindow {
        start_ms,
        end_ms,
        path: "/op/v3/device/scheduler/enable".into(),
        fault,
    });
    Ok(())
}

fn scenario_window(scenario: Scenario) -> Result<(i64, i64)> {
    let (start, end) = match scenario {
        Scenario::S1 | Scenario::S4 => ("2026-09-29T00:00:00Z", "2026-10-05T00:00:00Z"),
        Scenario::S2 => ("2026-09-24T17:10:00Z", "2026-09-27T14:15:00Z"),
        Scenario::S3 => ("2026-10-24T00:00:00Z", "2026-10-26T02:00:00Z"),
        Scenario::S3DstWithoutOvernightGroup => ("2027-03-27T00:00:00Z", "2027-03-29T02:00:00Z"),
        Scenario::S5 => ("2026-10-01T00:00:00Z", "2026-10-05T01:00:00Z"),
        Scenario::S6 => ("2026-10-04T00:00:00Z", "2026-10-06T02:00:00Z"),
        Scenario::S7 => ("2026-10-01T00:00:00Z", "2026-10-02T02:00:00Z"),
        Scenario::S8 => ("2026-10-01T00:00:00Z", "2026-10-31T00:00:00Z"),
        // Start at 08:00Z Saturday, through the following local
        // midnight so every write and cleanup can be observed.
        Scenario::S9 => ("2026-10-03T08:00:00Z", "2026-10-05T00:00:00Z"),
    };
    Ok((parse_rfc3339(start)?, parse_rfc3339(end)?))
}
fn work_mode_name(mode: crate::domain::WorkMode) -> &'static str {
    match mode {
        crate::domain::WorkMode::SelfUse => "SelfUse",
        crate::domain::WorkMode::Feedin => "Feedin",
        crate::domain::WorkMode::Backup => "Backup",
        crate::domain::WorkMode::ForceCharge => "ForceCharge",
        crate::domain::WorkMode::ForceDischarge => "ForceDischarge",
    }
}
fn raw_group((sh, sm, eh, em): (u8, u8, u8, u8), mode: &str, power: f64, soc: f64) -> Value {
    json!({"startHour":sh,"startMinute":sm,"endHour":eh,"endMinute":em,"workMode":mode,"extraParam":{"fdPwr":power,"fdSoc":soc,"minSocOnGrid":10.0,"maxSoc":90.0}})
}
fn group_label(raw: &Value) -> String {
    format!(
        "{:02}:{:02}-{:02}:{:02} {}",
        raw["startHour"].as_u64().unwrap_or(0),
        raw["startMinute"].as_u64().unwrap_or(0),
        raw["endHour"].as_u64().unwrap_or(0),
        raw["endMinute"].as_u64().unwrap_or(0),
        raw["workMode"].as_str().unwrap_or("?")
    )
}

#[cfg(test)]
mod credit_rule_tests {
    use super::*;

    fn event(kind: FlexEventKind, start: &str, end: &str) -> FlexEvent {
        FlexEvent {
            code: "arbitrary-event".into(),
            name: "credit test".into(),
            start_ms: parse_rfc3339(start).unwrap(),
            end_ms: parse_rfc3339(end).unwrap(),
            kind,
            joined: true,
            provider: "octopus".into(),
            upstream_confirmed: true,
            octopus_confirmed: true,
            capacity_status: FlexCapacityStatus::Available,
            reward_points_per_kwh: None,
        }
    }

    #[test]
    fn booked_happy_hour_on_an_arbitrary_date_is_credited() {
        let event = event(
            FlexEventKind::WeekendHappyHour,
            "2026-11-14T10:00:00Z",
            "2026-11-14T11:00:00Z",
        );
        assert_eq!(
            credited_import_kwh(
                &event,
                true,
                parse_rfc3339("2026-11-14T10:15:00Z").unwrap(),
                2.5,
                0.0
            ),
            2.5
        );
    }

    #[test]
    fn unbooked_happy_hour_is_not_credited() {
        let event = event(
            FlexEventKind::WeekendHappyHour,
            "2026-11-14T10:00:00Z",
            "2026-11-14T11:00:00Z",
        );
        assert_eq!(
            credited_import_kwh(
                &event,
                false,
                parse_rfc3339("2026-11-14T10:15:00Z").unwrap(),
                2.5,
                0.0
            ),
            0.0
        );
    }

    #[test]
    fn happy_hour_import_above_sixteen_kwh_is_paid() {
        let event = event(
            FlexEventKind::WeekendHappyHour,
            "2026-11-14T10:00:00Z",
            "2026-11-14T11:00:00Z",
        );
        let at = parse_rfc3339("2026-11-14T10:15:00Z").unwrap();
        assert_eq!(credited_import_kwh(&event, true, at, 10.0, 0.0), 10.0);
        assert_eq!(credited_import_kwh(&event, true, at, 10.0, 10.0), 6.0);
    }

    #[test]
    fn free_electricity_is_credited_without_a_booking() {
        let event = event(
            FlexEventKind::FreeElectricity,
            "2026-11-12T13:00:00Z",
            "2026-11-12T14:00:00Z",
        );
        assert_eq!(
            credited_import_kwh(
                &event,
                false,
                parse_rfc3339("2026-11-12T13:15:00Z").unwrap(),
                2.5,
                99.0
            ),
            2.5
        );
    }
}

#[cfg(test)]
mod settlement_and_rate_tests {
    use super::*;

    #[test]
    fn joined_results_calibrate_the_observed_power_down_outcomes() {
        let calibration = power_down_calibration();
        assert_eq!(calibration.resolved, 13);
        assert_eq!(calibration.successes, 10);
        assert_eq!(calibration.partial_successes, 1);
        assert_eq!(calibration.failures, 2);
        assert!((calibration.success_probability() - 10.0 / 13.0).abs() < f64::EPSILON);
    }

    #[test]
    fn rate_counts_a_rolling_day_separately_from_the_lifetime_total() {
        let audit = |ts_ms| FlexAuditRecord {
            site: "site-a".into(),
            event_code: "EVENT".into(),
            action: "schedule_write".into(),
            outcome: "failed".into(),
            dry_run: false,
            details: String::new(),
            ts_ms,
        };
        let day = 24 * 60 * MINUTE_MS;
        let audits = vec![
            audit(0),
            audit(1),
            audit(day),
            audit(day + 1),
            audit(2 * day),
        ];
        let rate = mutation_attempt_rates(&audits)["EVENT"];
        assert_eq!(rate.total, 5);
        assert_eq!(rate.worst_per_24h, 2);
    }
}

fn group_to_raw(group: &crate::domain::IntendedScheduleGroup) -> Value {
    json!({
        "startHour": group.start_hour,
        "startMinute": group.start_minute,
        "endHour": group.end_hour,
        "endMinute": group.end_minute,
        "workMode": work_mode_name(group.work_mode),
    })
}

/// Dateless FoxESS periods use inclusive minute endpoints.  The scenarios do
/// not create midnight-wrapping groups, so retain the conservative simple
/// comparison rather than inventing an unobserved wire behaviour.
fn groups_overlap(left: &Value, right: &Value) -> bool {
    let minutes = |raw: &Value, hour: &str, minute: &str| {
        raw[hour].as_u64().unwrap_or_default() * 60 + raw[minute].as_u64().unwrap_or_default()
    };
    let left_start = minutes(left, "startHour", "startMinute");
    let left_end = minutes(left, "endHour", "endMinute");
    let right_start = minutes(right, "startHour", "startMinute");
    let right_end = minutes(right, "endHour", "endMinute");
    left_start <= right_end && right_start <= left_end
}

#[cfg(test)]
mod s9_tests {
    use super::*;

    async fn run_variant(flip: S9Flip) -> RunResult {
        let simulation = Simulation::new_s9(flip, 48.0).expect("S9 construction");
        let directory = simulation
            .state_path
            .parent()
            .unwrap()
            .strip_prefix(std::env::temp_dir())
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            !directory.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*']),
            "invalid Windows directory name: {directory:?}"
        );
        let run = simulation.run().await.expect("S9 run");
        assert!(
            !run.money_breaker_tripped,
            "S9 {} fixed-code replay falsely tripped: {:?}",
            flip.label(),
            run.money_breaker_trip.as_ref().map(|trip| &trip.cause),
        );
        assert!(
            run.invariants.violations.is_empty(),
            "{:?}",
            run.invariants.violations
        );
        assert_eq!(
            run.audits
                .iter()
                .filter(|audit| {
                    audit.event_code == "EVENT_917_041026"
                        && audit.action == "schedule_write"
                        && local_date(audit.ts_ms) == "2026-10-03"
                })
                .count(),
            0,
            "no prior-day decision, including dry-run"
        );
        run
    }

    fn legacy_booked_event(run: &RunResult) -> &FlexEvent {
        run.events
            .iter()
            .find(|event| event.code == "EVENT_917_041026")
            .expect("captured EVENT_95")
    }

    fn assert_pre_event_delivery(run: &RunResult) {
        let (active, total) = s9_active_minutes(run, legacy_booked_event(run));
        assert!(active * 100 >= total * 90, "active {active}/{total}");
        assert!(run.audits.iter().any(|audit| {
            audit.event_code == "EVENT_917_041026"
                && audit.action == "schedule_write"
                && audit.outcome == "applied"
        }));
        assert!(run.audits.iter().any(|audit| {
            audit.event_code == "EVENT_917_041026"
                && audit.action == "schedule_cleanup"
                && audit.outcome == "removed"
                && local_date(audit.ts_ms) == "2026-10-04"
        }));
        let (paid, credited) = automation_costs(run);
        assert_eq!(paid, 0.0, "Happy Hour import must be credited, not paid");
        assert!(credited > 0.0);
    }

    #[tokio::test]
    async fn s9_flip_at_sunday_0700_local() {
        assert_pre_event_delivery(&run_variant(S9Flip::Local0700).await);
    }

    #[tokio::test]
    async fn s9_flip_at_sunday_1000_local() {
        assert_pre_event_delivery(&run_variant(S9Flip::Local1000).await);
    }

    #[tokio::test]
    async fn s9_flip_at_sunday_1055_local() {
        assert_pre_event_delivery(&run_variant(S9Flip::Local1055).await);
    }

    #[tokio::test]
    async fn s9_flip_at_sunday_1115_local_reports_partial_delivery() {
        let run = run_variant(S9Flip::Local1115).await;
        let (active, total) = s9_active_minutes(&run, legacy_booked_event(&run));
        assert_eq!((active, total), (35, 60));
    }

    #[tokio::test]
    async fn s9_never_flip_keeps_automation_off() {
        let run = run_variant(S9Flip::Never).await;
        assert_eq!(run.automation_device_writes, 0);
        assert!(run.audits.iter().all(|audit| {
            audit.event_code != "EVENT_917_041026"
                || audit.action != "schedule_write"
                || audit.outcome == "dry_run"
        }));
        let before_ten_local = parse_rfc3339("2026-10-04T09:00:00Z").unwrap();
        assert!(
            run.notifications.iter().any(|notification| {
                notification.event_code == "EVENT_917_041026"
                    && notification.title.contains("writes_disabled_pending")
                    && notification.ts < before_ten_local
            }),
            "writes-disabled warning must arrive before 10:00 local: {:?}",
            run.notifications
        );
        assert!(
            run.notifications.iter().any(|notification| {
                notification.event_code == "EVENT_917_041026"
                    && notification.title.contains("event_starts_60m_unscheduled")
                    && notification.ts < before_ten_local
            }),
            "unscheduled 60-minute warning must arrive before 10:00 local: {:?}",
            run.notifications
        );
    }
}
fn is_active(raw: &Value, ms: i64) -> bool {
    let local = chrono_tz::Europe::London
        .timestamp_millis_opt(ms)
        .single()
        .expect("timestamp");
    let minute = local.hour() * 60 + local.minute();
    let start = raw["startHour"].as_u64().unwrap_or(0) as u32 * 60
        + raw["startMinute"].as_u64().unwrap_or(0) as u32;
    let end = raw["endHour"].as_u64().unwrap_or(0) as u32 * 60
        + raw["endMinute"].as_u64().unwrap_or(0) as u32;
    start <= minute && minute <= end
}

fn sample_at(samples: &[TelemetrySample], now: i64) -> (f64, f64) {
    let chosen = samples
        .iter()
        .find(|sample| (sample.time_ms..sample.time_ms + 5 * MINUTE_MS).contains(&now))
        .or_else(|| {
            // The capture ends just after 03/10 00:00Z. Later days repeat 02/10's
            // overcast profile, explicitly reported as an assumption.
            samples.iter().find(|sample| {
                (sample.time_ms..sample.time_ms + 5 * MINUTE_MS)
                    .contains(&(now - 24 * 60 * MINUTE_MS))
            })
        })
        .unwrap_or(&samples[0]);
    (chosen.pv_w, chosen.load_kw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_fixture_preserves_captured_simulator_events() {
        let fixture: Value = serde_json::from_str(SAVING_SESSIONS_JSON).unwrap();
        assert!(fixture["_provenance"].as_str().unwrap().contains("account identifier redacted"));
        for booked in [false, true] {
            let source = SimOctopus::captured(SimClock::new(0), booked).unwrap();
            let events = source.events.lock().unwrap();
            let expected = [
                ("EVENT_916_011026", "2026-10-01T17:00:00Z", FlexEventKind::SavingSessionTurnDown),
                ("EVENT_917_041026", "2026-10-04T10:00:00Z", FlexEventKind::WeekendHappyHour),
                ("EVENT_918_041026", "2026-10-04T11:00:00Z", FlexEventKind::WeekendHappyHour),
                ("EVENT_919_041026", "2026-10-04T12:00:00Z", FlexEventKind::WeekendHappyHour),
                ("EVENT_920_041026", "2026-10-04T13:00:00Z", FlexEventKind::WeekendHappyHour),
            ];
            assert_eq!(events.len(), expected.len());
            for (actual, (code, start, kind)) in events.iter().zip(expected) {
                assert_eq!(actual.event.code, code);
                assert_eq!(actual.event.start_ms, parse_rfc3339(start).unwrap());
                assert_eq!(actual.event.end_ms - actual.event.start_ms, 3_600_000);
                assert_eq!(actual.event.kind, kind);
                assert_eq!(actual.booked, booked && code == "EVENT_917_041026");
            }
            assert_eq!(*source.tokens.lock().unwrap(), if booked { 0.0 } else { 2.0 });
        }
    }


    fn assert_breaker_armed(run: &RunResult, scenario: &str) {
        assert!(
            !run.money_breaker_tripped,
            "{scenario} fixed-code replay falsely tripped: {:?}",
            run.money_breaker_trip.as_ref().map(|trip| &trip.cause),
        );
    }

    async fn run_48(scenario: Scenario) -> RunResult {
        let run = Simulation::new(scenario, 48.0, true)
            .unwrap()
            .run()
            .await
            .unwrap();
        assert_breaker_armed(&run, scenario.name());
        run
    }

    #[tokio::test]
    async fn s1_fixed_replay_delivers_only_on_event_day_and_cleans_up() {
        // The fixture funds one booking, so booking order selects the 13:00 local slot.
        let run = Simulation::new(Scenario::S1, 48.0, true)
            .unwrap()
            .run()
            .await
            .unwrap();
        assert_breaker_armed(&run, "s1");
        assert!(
            run.invariants.violations.is_empty(),
            "{:?}",
            run.invariants.violations
        );
        let event = run
            .presence
            .values()
            .find(|presence| {
                presence.provenance == Provenance::Automation
                    && group_label(&presence.raw) == "13:00-13:59 ForceCharge"
            })
            .expect("13:00 group exists");
        assert_eq!(local_date(event.first_ms), "2026-10-04");
        assert_eq!(local_date(event.last_ms), "2026-10-04");
        let active = run
            .ledger
            .rows
            .iter()
            .filter(|row| {
                (parse_rfc3339("2026-10-04T12:00:00Z").unwrap()
                    ..parse_rfc3339("2026-10-04T13:00:00Z").unwrap())
                    .contains(&row.time_ms)
                    && row.provenance == Some(Provenance::Automation)
            })
            .count();
        assert!(active >= 54, "active {active}/60 minutes");
        assert!(run.audits.iter().any(|a| a.event_code == "EVENT_919_041026"
            && a.action == "book"
            && a.outcome == "booked"));
        assert!(run.audits.iter().any(|a| a.event_code == "EVENT_919_041026"
            && a.action == "schedule_cleanup"
            && a.outcome == "removed"));
    }

    #[tokio::test]
    async fn s4_dry_run_then_live_delivers_the_prebooked_event() {
        // A dry-run decision leaves the prebooked event eligible for a live write.
        let run = Simulation::new(Scenario::S4, 48.0, true)
            .unwrap()
            .run()
            .await
            .unwrap();
        assert_breaker_armed(&run, "s4");
        assert!(
            run.invariants.violations.is_empty(),
            "{:?}",
            run.invariants.violations
        );
        assert!(run.audits.iter().any(|a| a.event_code == "EVENT_917_041026"
            && a.action == "schedule_write"
            && a.outcome == "applied"));
        assert!(run.audits.iter().any(|a| a.event_code == "EVENT_917_041026"
            && a.action == "schedule_cleanup"
            && a.outcome == "removed"));
    }

    #[tokio::test]
    async fn s2_refusal_storm_is_bounded_and_non_failing() {
        let run = run_48(Scenario::S2).await;
        assert!(
            run.invariants.violations.is_empty(),
            "{:?}",
            run.invariants.violations
        );
        assert!(
            run.mutation_attempt_rates
                .values()
                .all(|rate| { rate.total <= 50 && rate.worst_per_24h <= 6 })
        );
        assert!(run.audits.iter().all(|audit| audit.outcome != "failed"));
    }

    #[tokio::test]
    async fn s3_owner_blocks_repeated_hour_with_a_typed_conflict() {
        let run = run_48(Scenario::S3).await;
        assert!(
            run.invariants.violations.is_empty(),
            "{:?}",
            run.invariants.violations
        );
        assert_eq!(run.owner_blocked.len(), 1);
        assert_eq!(run.owner_blocked[0].event_code, "DST_REPEAT_251026");
        assert!(run.audits.iter().any(|audit| audit.event_code == "DST_REPEAT_251026" && audit.outcome == "conflict"));
    }

    #[tokio::test]
    async fn s3_dst_without_overnight_group_exercises_the_skipped_hour() {
        let run = run_48(Scenario::S3DstWithoutOvernightGroup).await;
        assert!(
            run.invariants.violations.is_empty(),
            "{:?}",
            run.invariants.violations
        );
        assert!(
            run.audits
                .iter()
                .any(|audit| audit.event_code == "DST_SKIP_280327" && audit.outcome == "applied")
        );
    }

    #[tokio::test]
    async fn s5_restart_fixture_remains_deduplicated() {
        let run = run_48(Scenario::S5).await;
        assert!(
            run.invariants.violations.is_empty(),
            "{:?}",
            run.invariants.violations
        );
        assert_eq!(run.mutation_attempts["RESTART_HAPPY_041026"], 3);
        assert!(run.audits.iter().any(|audit| {
            audit.event_code == "RESTART_HAPPY_041026"
                && audit.action == "schedule_write"
                && audit.outcome == "already_present"
        }));
    }

    #[tokio::test]
    async fn s6_fault_ladder_is_bounded_and_cleanup_retries() {
        let run = run_48(Scenario::S6).await;
        assert!(
            run.invariants.violations.is_empty(),
            "{:?}",
            run.invariants.violations
        );
        assert!(run.mutation_attempts["OFFLINE_DOWN_051026"] <= 12);
        assert_eq!(
            run.device_unreachable,
            vec![DeviceUnreachable {
                event_code: "OFFLINE_DOWN_051026".into(),
                attempts: 5,
            }]
        );
        assert!(
            run.audits
                .iter()
                .any(|audit| audit.event_code == "FAULT_HAPPY_041026"
                    && audit.action == "schedule_write"
                    && audit.outcome == "failed")
        );
        assert!(
            run.audits
                .iter()
                .any(|audit| audit.event_code == "FAULT_HAPPY_041026"
                    && audit.action == "schedule_cleanup"
                    && audit.outcome == "removed")
        );
        assert!(
            !run.presence
                .values()
                .any(|group| group.provenance == Provenance::Automation
                    && local_date(group.last_ms).as_str() > "2026-10-05")
        );
    }

    #[tokio::test]
    async fn s7_terminal_cleanup_handles_restore_owner_edit_and_absence() {
        let run = run_48(Scenario::S7).await;
        assert!(
            run.invariants.violations.is_empty(),
            "{:?}",
            run.invariants.violations
        );
        assert!(
            run.timeline
                .iter()
                .any(|line| line.contains("Axle restored"))
        );
        assert!(
            run.audits
                .iter()
                .any(|audit| audit.event_code == "AXLE_RESTORE_HAPPY_011026"
                    && audit.action == "schedule_cleanup"
                    && audit.outcome == "removed")
        );
        assert!(
            run.audits
                .iter()
                .any(|audit| audit.event_code == "OWNER_EDIT_HAPPY_011026"
                    && audit.action == "schedule_cleanup"
                    && audit.outcome == "skipped_owner_edited")
        );
        assert!(
            run.audits
                .iter()
                .any(|audit| audit.event_code == "AXLE_ABSENT_HAPPY_011026"
                    && audit.action == "schedule_cleanup"
                    && audit.outcome == "already_absent")
        );
        for event in ["OWNER_EDIT_HAPPY_011026", "AXLE_ABSENT_HAPPY_011026"] {
            assert_eq!(
                run.audits
                    .iter()
                    .filter(|audit| audit.event_code == event && audit.action == "schedule_write")
                    .count(),
                1,
                "{event} was re-written after terminal cleanup"
            );
        }
        assert!(
            run.alerts
                .iter()
                .any(|alert| alert.code == "temporary_scheduler_group_owner_edited")
        );
        assert!(
            run.alerts
                .iter()
                .any(|alert| alert.code == "third_party_scheduler_group_disappeared")
        );
    }

    #[tokio::test]
    async fn s1_skipped_planner_gate_is_refused_by_the_guard() {
        let run = Simulation::new_with_sim_faults(
            Scenario::S1,
            48.0,
            true,
            SimFaultConfig {
                skip_planner_write_gate: true,
                ..SimFaultConfig::default()
            },
        )
        .unwrap()
        .run()
        .await
        .unwrap();

        assert!(
            run.invariants
                .violations
                .iter()
                .all(|violation| { !matches!(violation.invariant, "INV-1" | "INV-2") }),
            "{:?}",
            run.invariants.violations
        );
        assert!(
            run.audits.iter().any(|audit| {
                audit.event_code == "EVENT_919_041026"
                    && audit.action == "guard_refused"
                    && audit
                        .details
                        .contains("not on the inverter-local current date")
            }),
            "{:?}",
            run.audits
        );
        assert_eq!(
            automation_costs(&run).0,
            0.0,
            "automation paid import must remain £0.00"
        );
    }

    #[tokio::test]
    async fn s1_guard_bypass_watchdog_bounds_stray_group_to_one_interval() {
        let run = Simulation::new_with_sim_faults(
            Scenario::S1,
            48.0,
            true,
            SimFaultConfig {
                skip_planner_write_gate: true,
                bypass_hardware_guard: true,
                ..SimFaultConfig::default()
            },
        )
        .unwrap()
        .run()
        .await
        .unwrap();

        let write = run
            .audits
            .iter()
            .find(|audit| {
                audit.event_code == "EVENT_919_041026"
                    && audit.action == "schedule_write"
                    && audit.outcome == "applied"
            })
            .expect("guard bypass must allow the deliberately premature write");
        let removal = run
            .audits
            .iter()
            .find(|audit| {
                audit.event_code == "EVENT_919_041026"
                    && audit.action == "watchdog_removed"
                    && audit.outcome == "removed"
            })
            .expect("watchdog must remove the deliberately stray group");
        assert!(
            removal.ts_ms - write.ts_ms <= 5 * MINUTE_MS,
            "watchdog removal exceeded one interval: write={} removal={}",
            write.ts_ms,
            removal.ts_ms
        );

        let event_start = run
            .events
            .iter()
            .find(|event| event.code == "EVENT_919_041026")
            .expect("S1 Happy Hour fixture")
            .start_ms;
        let stray_import_kwh: f64 = run
            .ledger
            .rows
            .iter()
            .filter(|row| {
                row.time_ms < event_start
                    && row.provenance == Some(Provenance::Automation)
                    && row.mode == "ForceCharge"
            })
            .map(|row| row.import_kwh)
            .sum();
        let stray_cost_gbp: f64 = run
            .ledger
            .rows
            .iter()
            .filter(|row| {
                row.time_ms < event_start
                    && row.provenance == Some(Provenance::Automation)
                    && row.mode == "ForceCharge"
            })
            .map(|row| row.import_kwh * crate::sim::ledger::tariff_gbp_per_kwh(row.time_ms))
            .sum();
        // At 10.5 kW a five-minute watchdog interval bounds a worst-case
        // premature ForceCharge loss to 0.875 kWh / £0.2611 at the paid rate.
        assert!(
            stray_import_kwh <= 0.875 + f64::EPSILON,
            "stray loss {stray_import_kwh:.3} kWh"
        );
        assert!(
            stray_cost_gbp <= 0.2611 + f64::EPSILON,
            "stray loss £{stray_cost_gbp:.4}"
        );
    }

    #[tokio::test]
    async fn real_meter_trips_when_planner_guard_and_watchdog_all_fail() {
        let run = Simulation::new_with_sim_faults(
            Scenario::S1,
            48.0,
            true,
            SimFaultConfig {
                skip_planner_write_gate: true,
                bypass_hardware_guard: true,
                disable_watchdog: true,
                ..SimFaultConfig::default()
            },
        )
        .unwrap()
        .run()
        .await
        .unwrap();
        let trip = run
            .audits
            .iter()
            .find(|audit| audit.action == "breaker_trip")
            .expect("real meter breaker must trip");
        assert!(run.money_breaker_tripped);
        assert!(trip.details.contains("gridConsumption cumulative meter"));
        let paid_kwh: f64 = run
            .ledger
            .rows
            .iter()
            .filter(|row| {
                row.provenance == Some(Provenance::Automation) && row.time_ms <= trip.ts_ms
            })
            .map(|row| row.import_kwh)
            .sum();
        // The first counter sample establishes a baseline. The breaker then
        // sees full one-minute deltas, so it may contain at most one minute
        // beyond the 0.25 kWh threshold before receipt-bound cleanup lands.
        assert!(
            paid_kwh <= 0.25 + 10.5 / 60.0 + f64::EPSILON,
            "paid {paid_kwh:.3} kWh"
        );
        assert!(
            run.audits
                .iter()
                .any(|audit| audit.action == "breaker_cleanup" && audit.outcome == "removed")
        );
    }

    #[tokio::test]
    async fn meter_breaker_ignores_a_simulator_credit_model_error() {
        let run = Simulation::new_with_sim_faults(
            Scenario::S1,
            48.0,
            true,
            SimFaultConfig {
                skip_planner_write_gate: true,
                bypass_hardware_guard: true,
                disable_watchdog: true,
                simulator_credit_rule_disagrees: true,
            },
        )
        .unwrap()
        .run()
        .await
        .unwrap();
        assert!(
            run.money_breaker_tripped,
            "breaker must use its production meter rule"
        );
        assert!(
            run.audits
                .iter()
                .any(|audit| audit.action == "breaker_trip"),
            "the injected simulator accounting mutation cannot suppress the breaker"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s8_two_seed_three_day_soak_has_no_invariant_violation() {
        let mut runs = tokio::task::JoinSet::new();
        for seed in 0..2 {
            for policy in S8TurnDownPolicy::ALL {
                runs.spawn(async move {
                    let mut simulation = Simulation::new_seeded_soak_with_turn_down(
                        seed, 48.0, true, policy.action(),
                    )
                    .unwrap();
                    simulation.end_ms = simulation.start_ms + 3 * 24 * 60 * MINUTE_MS;
                    (seed, policy, simulation.run().await.unwrap())
                });
            }
        }
        while let Some(result) = runs.join_next().await {
            let (seed, policy, run) = result.unwrap();
            assert!(
                run.invariants.violations.is_empty(),
                "{} seed {seed}: {:?}",
                policy.label(),
                run.invariants.violations
            );
            if policy == S8TurnDownPolicy::NoAction {
                assert!(
                    !run.money_breaker_tripped,
                    "{} seed {seed} falsely tripped",
                    policy.label()
                );
            } else if run.money_breaker_tripped {
                assert!(
                    !run.breaker_blocked.is_empty(),
                    "{} seed {seed} tripped without an explicit INV-8 blocked_by_breaker classification",
                    policy.label(),
                );
            }
        }
    }

    // The full October run reaches both scheduled state reloads and the UK clock change.
    #[tokio::test]
    #[ignore = "10-seed 30-day soak; slow in debug builds, CI runs it in release (soak job)"]
    async fn s8_ten_seed_thirty_day_soak_has_no_invariant_violation() {
        let (index, count) = match std::env::var("BESS_SOAK_SHARD") {
            Ok(shard) => {
                let parse = |part: &str| -> Option<u64> {
                    if part.bytes().all(|byte| byte.is_ascii_digit()) {
                        part.parse().ok()
                    } else {
                        None
                    }
                };
                let (index, count) = shard
                    .split_once('/')
                    .and_then(|(index, count)| Some((parse(index)?, parse(count)?)))
                    .expect("BESS_SOAK_SHARD must be an unsigned index/count pair");
                assert!(
                    index < count,
                    "BESS_SOAK_SHARD index must be less than count"
                );
                (index, count)
            }
            Err(std::env::VarError::NotPresent) => (0, 1),
            Err(std::env::VarError::NotUnicode(_)) => {
                panic!("BESS_SOAK_SHARD must be an unsigned index/count pair")
            }
        };
        let seeds: Vec<_> = (0..10_u64).filter(|seed| seed % count == index).collect();
        assert!(!seeds.is_empty(), "BESS_SOAK_SHARD selects no seeds");
        eprintln!("30-day soak seeds: {seeds:?}");

        // Each seed owns a distinct durable state path, so run the independent
        // 30-day proofs on worker threads and keep the normal suite practical.
        let handles: Vec<_> = seeds
            .into_iter()
            .flat_map(|seed| {
                S8TurnDownPolicy::ALL.into_iter().map(move |policy| {
                    std::thread::spawn(move || {
                        tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .unwrap()
                            .block_on(
                                Simulation::new_seeded_soak_with_turn_down(
                                    seed,
                                    48.0,
                                    true,
                                    policy.action(),
                                )
                                .unwrap()
                                .run(),
                            )
                            .map(|run| (seed, policy, run))
                    })
                })
            })
            .collect();
        for handle in handles {
            let (seed, policy, run) = handle
                .join()
                .expect("seed worker panicked")
                .expect("seed run failed");
            assert!(
                run.invariants.violations.is_empty(),
                "{} seed {seed}: {:?}",
                policy.label(),
                run.invariants.violations
            );
            if policy == S8TurnDownPolicy::NoAction {
                assert!(
                    !run.money_breaker_tripped,
                    "{} seed {seed} falsely tripped",
                    policy.label()
                );
            } else if run.money_breaker_tripped {
                assert!(
                    !run.breaker_blocked.is_empty(),
                    "{} seed {seed} tripped without an explicit INV-8 blocked_by_breaker classification",
                    policy.label(),
                );
            }
        }
    }

    #[tokio::test]
    #[ignore = "extended 50-seed 30-day soak; run explicitly"]
    async fn s8_extended_fifty_seed_thirty_day_soak_has_no_invariant_violation() {
        for seed in 0..50 {
            let run = Simulation::new_seeded_soak(seed, 48.0, true)
                .unwrap()
                .run()
                .await
                .unwrap();
            assert!(
                run.invariants.violations.is_empty(),
                "seed {seed}: {:?}",
                run.invariants.violations
            );
        }
    }
}
