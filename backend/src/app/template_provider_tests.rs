//! Offline integration of both registered templates through the live poll tick.
use super::*;
use crate::{
    adapters::toml_config::TomlConfig,
    domain::{FlexAction, ScheduleMapError},
};

fn utc(time: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(time)
        .unwrap()
        .timestamp_millis()
}

fn config(
    import_start: i64,
    turn_down_start: i64,
    confirmed: bool,
    control_supported: bool,
) -> Site {
    let inverter = if control_supported {
        r#"{ type = "template_inverter", device = "demo" }"#
    } else {
        r#"{ type = "simulated" }"#
    };
    TomlConfig::parse(&format!(
        r#"
[[site]]
id = "template-site"
name = "Test site"

[[site.energy_provider]]
type = "template"
timezone = "Europe/London"
import_start_ms = {import_start}
turn_down_start_ms = {turn_down_start}
duration_ms = 3600000
confirmed = {confirmed}

[[inverter]]
site = "template-site"
id = "test-inverter"
name = "Fake scheduler"
manufacturer = "Template"
model = "Test"
source = {inverter}
"#
    ))
    .unwrap()
    .sites
    .remove(0)
}

struct Fixture {
    unit: OctopusUnit,
    provider: Arc<dyn FlexEventSource>,
    store: OctopusStateStore,
    cache: OctopusEventCache,
}

impl Fixture {
    fn new(site: &Site, path: PathBuf) -> Self {
        let unit = OctopusUnit::new(site).unwrap();
        let config = site.energy_provider.as_ref().unwrap();
        let provider = EnergyProviderFactory::build(
            &config.kind,
            &toml::Value::Table(config.settings.clone()),
            EnergyProviderContext {
                site_id: &unit.site,
                policy: &unit.policy,
                stored_key: None,
            },
        )
        .unwrap();
        Self {
            unit,
            provider,
            store: OctopusStateStore::load(path).unwrap(),
            cache: Arc::default(),
        }
    }

    async fn tick(&self, now: i64) -> Vec<String> {
        let outcome = octopus_tick(
            &self.unit.site,
            &self.unit.policy,
            self.provider.as_ref(),
            self.unit.control.as_deref(),
            &self.store,
            &self.cache,
            None,
            &NotificationDispatcher::disabled(),
            now,
            &OctopusTickContext::default(),
        )
        .await;
        assert!(outcome.fetch_succeeded);
        outcome.failures
    }

    async fn groups(&self) -> Vec<serde_json::Value> {
        self.unit
            .control
            .as_ref()
            .unwrap()
            .read_scheduler_groups()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn template_charge_is_dry_run_then_same_local_date_only_and_cleans_up_on_restart() {
    // 23:00 UTC on 1 June is already midnight BST on 2 June.
    let previous_local_day = utc("2026-06-01T22:59:00Z");
    let event_local_day = utc("2026-06-01T23:00:00Z");
    let start = utc("2026-06-02T12:00:00Z");
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("state.json");
    let mut site = config(start, start + 7_200_000, true, true);
    let policy = site.flex_policy_mut().unwrap();
    assert!(policy.dry_run);
    assert!(!policy.auto_join);
    policy.auto_join = true; // The provider deliberately leaves join unsupported.
    let mut fixture = Fixture::new(&site, path.clone());
    assert!(!fixture.provider.capabilities().requires_join);
    assert!(fixture.tick(event_local_day).await.is_empty());
    assert!(fixture.groups().await.is_empty());
    assert!(fixture.store.ledger(&fixture.unit.site).is_empty());

    fixture.unit.policy.dry_run = false;
    assert!(fixture.tick(previous_local_day).await.is_empty());
    assert!(fixture.groups().await.is_empty());
    assert!(fixture.tick(event_local_day).await.is_empty());
    let groups = fixture.groups().await;
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["work_mode"], "ForceCharge");
    assert_eq!(groups[0]["start_hour"], 13);
    assert_eq!(groups[0]["end_minute"], 59);
    assert!(
        !fixture.cache.read().unwrap()[&fixture.unit.site]
            .as_ref()
            .unwrap()[0]
            .joined
    );
    assert!(
        fixture.store.site(&fixture.unit.site)["template:cheap-slot"]
            .receipt
            .is_some()
    );

    // Retain the fake physical device while reopening only the durable store.
    drop(fixture.store);
    fixture.store = OctopusStateStore::load(path).unwrap();
    let cleanup = purge_expired_receipts_at_startup(
        &fixture.unit.site,
        &fixture.unit.policy,
        fixture.unit.control.as_deref(),
        &fixture.store,
        None,
        &NotificationDispatcher::disabled(),
        start + 3_600_000,
    )
    .await;
    assert!(cleanup.is_empty(), "{cleanup:?}");
    assert!(fixture.groups().await.is_empty());
    let state = fixture.store.site(&fixture.unit.site);
    assert!(state
        .get("template:cheap-slot")
        .is_none_or(|receipt| receipt.receipt.is_none()));
}

#[tokio::test]
async fn template_refuses_unconfirmed_import_and_cross_midnight() {
    let start = utc("2026-06-02T12:00:00Z");
    let crossing_start = utc("2026-06-02T22:30:00Z"); // 23:30–00:30 BST
    for (start, confirmed, reason) in [
        (start, false, ScheduleMapError::UnconfirmedImportIncentive),
        (crossing_start, true, ScheduleMapError::CrossesLocalMidnight),
    ] {
        let scratch = tempfile::tempdir().unwrap();
        let mut site = config(start, start + 7_200_000, confirmed, true);
        site.flex_policy_mut().unwrap().dry_run = false;
        let fixture = Fixture::new(&site, scratch.path().join("state.json"));
        let failures = fixture.tick(start).await;
        assert_eq!(
            failures,
            vec![format!("template:cheap-slot: schedule intent: {reason}")]
        );
        let events = fixture.provider.events().await.unwrap();
        assert_eq!(
            event_to_schedule(&events[0], &fixture.unit.policy),
            Err(reason)
        );
        assert!(fixture.groups().await.is_empty());
        assert!(fixture.store.ledger(&fixture.unit.site).is_empty());
    }
}

#[tokio::test]
async fn template_turn_down_requires_discharge_power_and_floor_and_refuses_charge() {
    let start = utc("2026-06-02T12:00:00Z");
    let scratch = tempfile::tempdir().unwrap();
    let mut site = config(start, start, true, true);
    let policy = site.flex_policy_mut().unwrap();
    policy.dry_run = false;
    policy.actions.import_incentive = FlexAction::NoAction;
    policy.actions.demand_turn_down = FlexAction::ForceCharge;
    let mut fixture = Fixture::new(&site, scratch.path().join("state.json"));
    let events = fixture.provider.events().await.unwrap();
    let turn_down = &events[1];
    assert_eq!(fixture.tick(start).await.len(), 1);
    assert_eq!(
        event_to_schedule(turn_down, &fixture.unit.policy),
        Err(ScheduleMapError::UnsafeTurnDownForceCharge)
    );
    assert!(fixture.groups().await.is_empty());

    fixture.unit.policy.actions.demand_turn_down = FlexAction::ForceDischarge;
    for (power, floor) in [(None, None), (Some(2_000.0), None), (None, Some(35.0))] {
        fixture.unit.policy.discharge_power_w = power;
        fixture.unit.policy.discharge_floor_soc_pct = floor;
        assert_eq!(fixture.tick(start).await.len(), 1);
        assert_eq!(
            event_to_schedule(turn_down, &fixture.unit.policy),
            Err(ScheduleMapError::MissingDischargePolicy)
        );
        assert!(fixture.groups().await.is_empty());
    }
    fixture.unit.policy.discharge_power_w = Some(2_000.0);
    fixture.unit.policy.discharge_floor_soc_pct = Some(35.0);
    assert!(fixture.tick(start).await.is_empty());
    let groups = fixture.groups().await;
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["work_mode"], "ForceDischarge");
    assert_eq!(groups[0]["fd_pwr"], 2_000.0);
    assert_eq!(groups[0]["fd_soc"], 35.0);
}

#[tokio::test]
async fn template_reports_why_it_skips_a_monitor_only_inverter() {
    let start = utc("2026-06-02T12:00:00Z");
    let scratch = tempfile::tempdir().unwrap();
    let mut site = config(start, start + 7_200_000, true, false);
    site.flex_policy_mut().unwrap().dry_run = false;
    let fixture = Fixture::new(&site, scratch.path().join("state.json"));
    let log_path = scratch.path().join("tick.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(log)
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    assert!(fixture.tick(start).await.is_empty());
    assert!(fixture.unit.control.is_none());
    assert!(fixture.store.ledger(&fixture.unit.site).is_empty());
    assert!(std::fs::read_to_string(log_path)
        .unwrap()
        .contains("no controllable inverter"));
}

#[test]
fn template_charge_guard_independently_requires_confirmation_and_safe_kind() {
    let start = utc("2026-06-02T12:00:00Z");
    let scratch = tempfile::tempdir().unwrap();
    let site = config(start, start, true, true);
    let fixture = Fixture::new(&site, scratch.path().join("state.json"));
    let mut event = FlexEvent {
        code: "incentive".into(),
        name: "Slot".into(),
        start_ms: start,
        end_ms: start + 3_600_000,
        kind: FlexEventKind::ImportIncentive,
        provider: "template".into(),
        upstream_confirmed: true,
        joined: true,
        octopus_confirmed: false,
        capacity_status: Default::default(),
        reward_points_per_kwh: None,
    };
    let policy = &fixture.unit.policy;
    let ScheduleIntent::Group(mut group) = event_to_schedule(&event, policy).unwrap() else {
        panic!("expected a charge group");
    };
    assert!(guard_automation_write(&group, &event, true, policy, start).is_ok());
    event.upstream_confirmed = false;
    assert!(guard_automation_write(&group, &event, true, policy, start).is_err());
    event.upstream_confirmed = true;
    event.kind = FlexEventKind::DemandTurnDown;
    assert!(guard_automation_write(&group, &event, true, policy, start).is_err());
    group.work_mode = crate::domain::WorkMode::ForceDischarge;
    assert!(guard_automation_write(&group, &event, true, policy, start).is_err());
}
