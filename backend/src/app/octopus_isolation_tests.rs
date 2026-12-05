//! Two-site proofs over the production tick, store, planner and supervisor.
use super::*;

#[tokio::test]
async fn octopus_isolation_credits_follow_only_the_requested_sites_client() {
    struct CreditSource(u32);
    #[async_trait]
    impl FlexEventSource for CreditSource {
    fn capabilities(&self) -> crate::ports::ProviderCapabilities {
        crate::ports::ProviderCapabilities {
            has_credits: true,
            ..Default::default()
        }
    }

        fn credits(&self) -> Option<crate::ports::OctopusCredits> {
            Some(crate::ports::OctopusCredits { token_balance: self.0, updated_at_ms: 123 })
        }
        async fn events(&self) -> Result<Vec<FlexEvent>, String> { unreachable!("read cache only") }
        async fn join(&self, _: &str) -> Result<(), FlexMutationError> { unreachable!("read cache only") }
        async fn book(&self, _: &str) -> Result<(), FlexMutationError> { unreachable!("read cache only") }
    }
    let scratch = Scratch::new();
    let supervisor = supervisor(vec![], &scratch);
    for (site, balance) in [("site-a", 2), ("site-b", 1)] {
        let idle = || AbortOnDrop(tokio::spawn(std::future::pending()));
        supervisor.running.lock().unwrap().octopus.insert(site.into(), OctopusPollTask {
            sig: site.into(), client: Arc::new(CreditSource(balance)),
            _handle: idle(), _watchdog: idle(), _breaker: idle(),
        });
    }
    assert_eq!(supervisor.credits_for_site("site-a").unwrap().token_balance, 2);
    assert_eq!(supervisor.credits_for_site("site-b").unwrap().token_balance, 1);
    assert!(supervisor.credits_for_site("unknown").is_none());
    supervisor.running.lock().unwrap().octopus.remove("site-a");
    assert!(supervisor.credits_for_site("site-a").is_none());
    assert_eq!(supervisor.credits_for_site("site-b").unwrap().token_balance, 1);
}
use crate::domain::{FlexAction, IntendedScheduleGroup};
use std::sync::atomic::{AtomicU64, Ordering};

#[tokio::test]
async fn octopus_policy_commits_reconcile_and_control_the_following_tick() {
    let scratch = Scratch::new();
    let mut p = policy();
    p.auto_join = true;
    p.max_happy_hours_per_weekend = 2;
    p.account_number = "${BESS_POLICY_ACCOUNT_INTENTIONALLY_UNSET}".into();
    p.state_path = scratch.0.join("policy-state.json").to_string_lossy().into_owned();
    let mut s = site("policy", "POLICY", p);
    // Real supervisor reconciliation, with no network-capable inverter source.
    s.inverters.clear();
    let supervisor = Arc::new(supervisor(vec![s], &scratch));
    supervisor.reconcile();
    let router = crate::adapters::rest_api::routes(supervisor.clone(), None, None, supervisor.clone(),
        Arc::new(crate::adapters::axle::AxleClientFactory))
        .layer(axum::Extension(crate::adapters::auth::AuthContext {
            identity: Some("policy-admin@example.invalid".into()), role: crate::adapters::auth::Role::Admin,
            scope: crate::adapters::auth::Scope::All, ingress: crate::adapters::auth::Ingress::AdminNetwork, site_order: vec![],
        }));
    let store = OctopusStateStore::load(scratch.0.join("tick-state.json")).unwrap();
    let cache = Arc::new(RwLock::new(HashMap::new()));
    let control = Control::default();
    let charge = event(FlexEventKind::WeekendHappyHour, true, 14);
    let now = charge.start_ms - 60_000;
    let source = Source::new(vec![charge.clone()]);
    let mut previous_task = supervisor.running.lock().unwrap().octopus["policy"]._handle.0.id();
    for (dry_run, writes) in [(true, 0), (false, 1)] {
        use tower::ServiceExt;
        let response = router.clone().oneshot(axum::http::Request::builder().method("PUT")
            .uri("/api/plants/policy/octopus/policy").header("content-type", "application/json")
            .body(axum::body::Body::from(serde_json::json!({"auto_join":true,"dry_run":dry_run}).to_string())).unwrap()).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let unit = OctopusUnit::new(&supervisor.snapshot().sites[0]).unwrap();
        {
            let running = supervisor.running.lock().unwrap();
            let task = &running.octopus["policy"];
            assert_ne!(task._handle.0.id(), previous_task, "committed policy restarts the running loop");
            assert_eq!(task.sig, unit.sig, "running loop must carry precisely the committed policy");
            previous_task = task._handle.0.id();
        }
        // The production tick, fed by the same unit policy as the reconciled
        // poll task; only the external Octopus/inverter boundaries are fakes.
        let outcome = tick("policy", &unit.policy, &source, &control, &store, &cache, now).await;
        assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
        assert_eq!(control.writes.lock().unwrap().len(), writes);
    }
    let mut join = event(FlexEventKind::SavingSessionTurnDown, false, 18);
    join.code = "NEXT-SAVING-SESSION".into();
    let mut book = event(FlexEventKind::WeekendHappyHour, false, 15);
    book.code = "NEXT-HAPPY-HOUR".into();
    *source.events.lock().unwrap() = Ok(vec![join, book]);
    for (auto_join, mutations) in [(false, 0), (true, 2)] {
        use tower::ServiceExt;
        let response = router.clone().oneshot(axum::http::Request::builder().method("PUT")
            .uri("/api/plants/policy/octopus/policy").header("content-type", "application/json")
            .body(axum::body::Body::from(serde_json::json!({"auto_join":auto_join,"dry_run":false}).to_string())).unwrap()).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let unit = OctopusUnit::new(&supervisor.snapshot().sites[0]).unwrap();
        {
            let running = supervisor.running.lock().unwrap();
            let task = &running.octopus["policy"];
            assert_ne!(task._handle.0.id(), previous_task);
            assert_eq!(task.sig, unit.sig);
            previous_task = task._handle.0.id();
        }
        let outcome = tick("policy", &unit.policy, &source, &control, &store, &cache, now).await;
        assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);
        assert_eq!(source.mutations.lock().unwrap().len(), mutations, "join and book follow the newly committed switch");
    }
    let mutations = source.mutations.lock().unwrap();
    assert!(mutations.iter().any(|value| value.starts_with("join:")));
    assert!(mutations.iter().any(|value| value.starts_with("book:")));
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self::new_in(&std::env::temp_dir())
    }

    fn new_in(parent: &Path) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = parent.join(format!(
            "bess-isolation-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn policy() -> OctopusSiteCfg {
    OctopusSiteCfg {
        api_key: "${PATH}".into(),
        account_number: "A-ISOLATION".into(),
        supply_point: "9990000000000".into(),
        policy: crate::domain::FlexPolicy {
            dry_run: false,
            charge_power_w: Some(4_000.0),
            target_soc_pct: Some(80.0),
            discharge_power_w: Some(2_000.0),
            discharge_floor_soc_pct: Some(40.0),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn site(id: &str, sn: &str, policy: OctopusSiteCfg) -> Site {
    serde_json::from_value(serde_json::json!({
        "id": id, "name": id, "octopus": policy,
        "inverters": [{"id": format!("{id}-inverter"), "name": id,
            "manufacturer": "FoxESS", "model": "test", "batteries": [],
            "source": {"type": "foxess_cloud", "device_sn": sn, "api_key": "${PATH}"}}]
    }))
    .unwrap()
}

fn supervisor(sites: Vec<Site>, scratch: &Scratch) -> Supervisor {
    let cfg = Arc::new(RwLock::new(AppConfig {
        auth: None,
        tailnet: None,
        cf_access: None,
        server: crate::ports::ServerCfg {
            ws_addr: "127.0.0.1:0".into(),
            poll_ms: 1_000, ui_dir: None,
        },
        history: None,
        alerts: None,
        notify: None,
        narrative: None,
        sites,
        orphans: vec![],
        models: BTreeMap::new(),
    }));
    Supervisor::new(
        Arc::clone(&cfg),
        WsApi::new(cfg),
        Arc::new(crate::adapters::toml_config::TomlConfig {
            path: scratch.0.join("sites.toml"),
        }),
        None,
        NotificationDispatcher::disabled(),
        InstanceMode::production(),
    )
}

fn event(kind: FlexEventKind, joined: bool, hour: u32) -> FlexEvent {
    let start_ms = Utc
        .with_ymd_and_hms(2026, 11, 8, hour, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();
    FlexEvent {
        // Intentionally identical at both accounts: this must never be a global key.
        code: "SAME-OCTOPUS-EVENT".into(),
        name: "Isolation proof".into(),
        start_ms,
        end_ms: start_ms + 3_600_000,
        kind,
        joined,
        provider: "octopus".into(),
        upstream_confirmed: joined,
        octopus_confirmed: joined,
        capacity_status: FlexCapacityStatus::Available,
        reward_points_per_kwh: None,
    }
}

fn snapshot(store: &OctopusStateStore, site: &str) -> serde_json::Value {
    let all = serde_json::to_value(&*store.state.lock().unwrap()).unwrap();
    serde_json::json!({
        "events": all["sites"][site], "ledger": all["automation_ledger"][site],
        "breaker": all["money_breakers"][site], "observation": all["scheduler_observations"][site],
    })
}

struct Source {
    events: Mutex<Result<Vec<FlexEvent>, String>>,
    mutations: Mutex<Vec<String>>,
    refuse: bool,
}

impl Source {
    fn new(events: Vec<FlexEvent>) -> Self {
        Self {
            events: Mutex::new(Ok(events)),
            mutations: Mutex::default(),
            refuse: false,
        }
    }
}

#[async_trait]
impl FlexEventSource for Source {
    fn capabilities(&self) -> crate::ports::ProviderCapabilities {
        crate::ports::ProviderCapabilities {
            requires_join: true,
            supports_booking: true,
            has_credits: true,
            weekly_booking_limit: Some(2),
            ..Default::default()
        }
    }

    async fn events(&self) -> Result<Vec<FlexEvent>, String> {
        self.events.lock().unwrap().clone()
    }
    async fn join(&self, code: &str) -> Result<(), FlexMutationError> {
        self.mutations.lock().unwrap().push(format!("join:{code}"));
        if self.refuse {
            Err(FlexMutationError {
                error_code: Some("KT-CT-4124".into()),
                message: "account refusal".into(),
            })
        } else {
            Ok(())
        }
    }
    async fn book(&self, code: &str) -> Result<(), FlexMutationError> {
        self.mutations.lock().unwrap().push(format!("book:{code}"));
        Ok(())
    }
}

#[derive(Default)]
struct Control {
    sn: String,
    groups: Mutex<Vec<serde_json::Value>>,
    writes: Mutex<Vec<IntendedScheduleGroup>>,
    cleanups: Mutex<Vec<serde_json::Value>>,
    fail_writes: bool,
    attempts: Mutex<usize>,
}

#[async_trait]
impl SchedulerControl for Control {
    async fn read_scheduler_groups(&self) -> anyhow::Result<Vec<serde_json::Value>> {
        Ok(self.groups.lock().unwrap().clone())
    }
    async fn append_schedule_group_durable(
        &self,
        group: &IntendedScheduleGroup,
        dry_run: bool,
        persist: &(dyn for<'a> Fn(&'a SchedulerReceipt) -> anyhow::Result<()> + Send + Sync),
    ) -> anyhow::Result<SchedulerApplyResult> {
        if dry_run {
            return Ok(SchedulerApplyResult::DryRun);
        }
        *self.attempts.lock().unwrap() += 1;
        let raw = serde_json::json!({
            "startHour": group.start_hour, "startMinute": group.start_minute,
            "endHour": group.end_hour, "endMinute": group.end_minute,
            "workMode": format!("{:?}", group.work_mode),
            "extraParam": {"fdPwr": group.fd_pwr, "fdSoc": group.fd_soc}
        });
        let receipt: SchedulerReceipt = serde_json::from_value(serde_json::json!({
            "group": raw, "verified_index": self.groups.lock().unwrap().len()
        }))?;
        persist(&receipt)?;
        anyhow::ensure!(!self.fail_writes, "site-specific inverter write failure");
        self.groups.lock().unwrap().push(raw);
        self.writes.lock().unwrap().push(group.clone());
        Ok(SchedulerApplyResult::Applied(receipt))
    }
    async fn cleanup_schedule_group(
        &self,
        receipt: &SchedulerReceipt,
        dry_run: bool,
    ) -> anyhow::Result<SchedulerCleanupResult> {
        if dry_run {
            return Ok(SchedulerCleanupResult::DryRun);
        }
        self.cleanups.lock().unwrap().push(receipt.raw_group());
        self.groups
            .lock()
            .unwrap()
            .retain(|group| !receipt.matches_group(group));
        Ok(SchedulerCleanupResult::Removed)
    }
    fn device_sn(&self) -> &str {
        &self.sn
    }
}

async fn tick(
    site: &str,
    policy: &FlexPolicy,
    source: &Source,
    control: &Control,
    store: &OctopusStateStore,
    cache: &OctopusEventCache,
    now: i64,
) -> OctopusTickOutcome {
    octopus_tick(
        site,
        policy,
        source,
        Some(control),
        store,
        cache,
        None,
        &NotificationDispatcher::disabled(),
        now,
        &OctopusTickContext::default(),
    )
    .await
}

#[test]
fn octopus_isolation_state_path_aliases_share_one_writer_before_and_after_creation() {
    let cwd = std::env::current_dir().unwrap();
    let scratch = Scratch::new_in(&cwd.join("target"));
    let supervisor = supervisor(vec![], &scratch);
    let path = scratch.0.join("state.json");
    let relative = path.strip_prefix(&cwd).unwrap();
    let nested = scratch.0.join("sub/../state.json");
    let direct = supervisor
        .octopus_state_store(path.to_str().unwrap())
        .unwrap();
    // The alias's parent is allowed to be absent: no new state file exists yet.
    let alias = supervisor
        .octopus_state_store(nested.to_str().unwrap())
        .unwrap();
    assert!(
        Arc::ptr_eq(&direct, &alias),
        "path aliases must not create independent read/modify/write snapshots"
    );
    assert!(Arc::ptr_eq(
        &direct,
        &supervisor
            .octopus_state_store(relative.to_str().unwrap())
            .unwrap()
    ));
    direct
        .update_site("site-a", |events| {
            events.insert("same".into(), DurableOctopusEvent::default());
        })
        .unwrap();
    for spelling in [&path, relative, &nested] {
        let existing = supervisor
            .octopus_state_store(spelling.to_str().unwrap())
            .unwrap();
        assert!(Arc::ptr_eq(&direct, &existing));
    }
    alias
        .update_site("site-b", |events| {
            events.insert("same".into(), DurableOctopusEvent::default());
        })
        .unwrap();
    let reloaded = OctopusStateStore::load(path).unwrap();
    assert!(reloaded.site("site-a").contains_key("same"));
    assert!(reloaded.site("site-b").contains_key("same"));
}

#[test]
fn octopus_isolation_units_bind_only_their_own_policy_and_inverter() {
    let mut a = policy();
    a.api_key = "${OCTOPUS_API_Site_A}".into();
    a.account_number = "${OCTOPUS_ACCOUNT_Site_A}".into();
    a.supply_point = "${OCTOPUS_MPAN_Site_A}".into();
    let mut b = policy();
    b.api_key = "${OCTOPUS_API_Site_B}".into();
    b.account_number = "${OCTOPUS_ACCOUNT_Site_B}".into();
    b.supply_point = "${OCTOPUS_MPAN_Site_B}".into();
    b.poll_ms = Some(1_800_000);
    b.dry_run = true;
    b.target_soc_pct = Some(65.0);
    let a = site("site-a", "00XX000000XX001", a);
    let b = site("site-b", "00XX000000XX002", b);
    let mut ua = OctopusUnit::new(&a).unwrap();
    let ub = OctopusUnit::new(&b).unwrap();
    assert_eq!(ua.site, "site-a");
    assert_eq!(ub.site, "site-b");
    assert_eq!(ua.control.as_ref().unwrap().device_sn(), "00XX000000XX001");
    assert_eq!(ub.control.as_ref().unwrap().device_sn(), "00XX000000XX002");
    assert_eq!(ua.octopus_config, a.octopus);
    assert_eq!(ub.octopus_config, b.octopus);
    assert_eq!(ua.poll, Duration::from_millis(OCTOPUS_POLL_FLOOR_MS));
    assert_eq!(ub.poll, Duration::from_millis(1_800_000));
    ua.policy.target_soc_pct = Some(100.0);
    assert_eq!(ub.policy.target_soc_pct, Some(65.0));
}

#[tokio::test]
async fn octopus_isolation_opposite_power_down_strategies_survive_same_event_and_restart() {
    let scratch = Scratch::new();
    let path = scratch.0.join("state.json");
    let store = OctopusStateStore::load(path.clone()).unwrap();
    let cache = Arc::new(RwLock::new(HashMap::new()));
    let e = event(FlexEventKind::SavingSessionTurnDown, false, 18);
    let now = e.start_ms - 3_600_000;
    let mut a = policy();
    a.auto_join = true;
    a.actions.saving_session_turn_down = FlexAction::NoAction;
    let mut b = a.clone();
    b.actions.saving_session_turn_down = FlexAction::ForceDischarge;
    b.discharge_power_w = Some(1_200.0);
    b.discharge_floor_soc_pct = Some(55.0);
    let sa = Source::new(vec![e.clone()]);
    let sb = Source::new(vec![e.clone()]);
    let ca = Control::default();
    let cb = Control::default();
    let (ra, rb) = tokio::join!(
        tick("site-a", &a, &sa, &ca, &store, &cache, now),
        tick("site-b", &b, &sb, &cb, &store, &cache, now)
    );
    assert!(ra.failures.is_empty(), "{:?}", ra.failures);
    assert!(rb.failures.is_empty(), "{:?}", rb.failures);
    assert_eq!(sa.mutations.lock().unwrap().len(), 1);
    assert_eq!(sb.mutations.lock().unwrap().len(), 1);
    assert!(ca.writes.lock().unwrap().is_empty());
    let writes = cb.writes.lock().unwrap().clone();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].work_mode, crate::domain::WorkMode::ForceDischarge);
    assert_eq!(writes[0].fd_pwr, Some(1_200.0));
    assert_eq!(writes[0].fd_soc, Some(55.0));
    assert!(store.site("site-a")[&e.code].receipt.is_none());
    assert!(store.site("site-b")[&e.code].receipt.is_some());
    drop(store);
    let store = OctopusStateStore::load(path).unwrap();
    for (id, p, s, c) in [("site-a", &a, &sa, &ca), ("site-b", &b, &sb, &cb)] {
        assert!(tick(id, p, s, c, &store, &cache, now + 60_000)
            .await
            .failures
            .is_empty());
        assert_eq!(
            s.mutations.lock().unwrap().len(),
            1,
            "restart must not rejoin either account"
        );
    }
    assert_eq!(cb.writes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn octopus_isolation_charge_power_soc_cap_and_dry_run_are_per_site() {
    let scratch = Scratch::new();
    let store = OctopusStateStore::load(scratch.0.join("state.json")).unwrap();
    let cache = Arc::new(RwLock::new(HashMap::new()));
    let e = event(FlexEventKind::WeekendHappyHour, true, 14);
    let now = e.start_ms - 60_000;
    let mut a = policy();
    a.charge_power_w = Some(10_500.0);
    a.target_soc_pct = Some(90.0);
    let mut b = policy();
    b.charge_power_w = Some(5_000.0);
    b.target_soc_pct = Some(65.0);
    b.free_import_cap_kwh = Some(2.5);
    let sa = Source::new(vec![e.clone()]);
    let sb = Source::new(vec![e]);
    let ca = Control::default();
    let cb = Control::default();
    assert!(tick("site-a", &a, &sa, &ca, &store, &cache, now)
        .await
        .failures
        .is_empty());
    assert!(tick("site-b", &b, &sb, &cb, &store, &cache, now)
        .await
        .failures
        .is_empty());
    let wa = ca.writes.lock().unwrap()[0].clone();
    let wb = cb.writes.lock().unwrap()[0].clone();
    assert_eq!(
        (wa.fd_pwr, wa.fd_soc, wa.end_minute),
        (Some(10_500.0), Some(90.0), 59)
    );
    assert_eq!(
        (wb.fd_pwr, wb.fd_soc, wb.end_minute),
        (Some(5_000.0), Some(65.0), 29)
    );
    assert_eq!(
        store.ledger("site-a")[0].receipt.raw_group(),
        ca.groups.lock().unwrap()[0]
    );
    assert_eq!(
        store.ledger("site-b")[0].receipt.raw_group(),
        cb.groups.lock().unwrap()[0]
    );
    // A third, observing site must not inherit either site's live-write gate.
    b.dry_run = true;
    let cc = Control::default();
    assert!(tick("observer", &b, &sb, &cc, &store, &cache, now)
        .await
        .failures
        .is_empty());
    assert!(cc.groups.lock().unwrap().is_empty());
    assert_eq!(ca.writes.lock().unwrap().len(), 1);
    assert_eq!(cb.writes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn octopus_isolation_refusal_backoff_and_fetch_failure_do_not_block_other_site() {
    let scratch = Scratch::new();
    let store = OctopusStateStore::load(scratch.0.join("state.json")).unwrap();
    let cache = Arc::new(RwLock::new(HashMap::new()));
    let e = event(FlexEventKind::SavingSessionTurnDown, false, 18);
    let now = e.start_ms - 3_600_000;
    let mut p = policy();
    p.auto_join = true;
    let mut sa = Source::new(vec![e.clone()]);
    sa.refuse = true;
    let sb = Source::new(vec![e.clone()]);
    let ca = Control::default();
    let cb = Control::default();
    assert!(
        tick("site-a", &p, &sa, &ca, &store, &cache, now)
            .await
            .fetch_succeeded
    );
    let before = snapshot(&store, "site-a");
    let result = tick("site-b", &p, &sb, &cb, &store, &cache, now).await;
    assert!(result.failures.is_empty(), "{:?}", result.failures);
    assert_eq!(snapshot(&store, "site-a"), before);
    assert!(store.site("site-a")[&e.code].refusal.is_some());
    assert!(store.site("site-b")[&e.code].joined);
    assert!(store.site("site-b")[&e.code].refusal.is_none());
    tick("site-a", &p, &sa, &ca, &store, &cache, now + 60_000).await;
    assert_eq!(
        sa.mutations.lock().unwrap().len(),
        1,
        "Site A refusal still backs off"
    );
    assert_eq!(
        sb.mutations.lock().unwrap().len(),
        1,
        "Site B was allowed to join independently"
    );
    let other_state = snapshot(&store, "site-b");
    let other_cache = cache.read().unwrap()["site-b"].clone();
    *sa.events.lock().unwrap() = Err("Site A authentication failed".into());
    assert!(
        !tick("site-a", &p, &sa, &ca, &store, &cache, now + 120_000)
            .await
            .fetch_succeeded
    );
    assert_eq!(cache.read().unwrap()["site-b"], other_cache);
    assert_eq!(snapshot(&store, "site-b"), other_state);
}

#[test]
fn octopus_isolation_weekly_bookings_and_caps_are_not_shared_between_accounts() {
    let scratch = Scratch::new();
    let path = scratch.0.join("state.json");
    let store = OctopusStateStore::load(path.clone()).unwrap();
    for hour in [10, 11] {
        let mut e = event(FlexEventKind::WeekendHappyHour, true, hour);
        e.code = format!("prior-{hour}");
        record_happy_hour_booking(&store, "site-a", &e).unwrap();
    }
    drop(store);
    let store = OctopusStateStore::load(path).unwrap();
    let mut p = policy();
    p.auto_join = true;
    let e = event(FlexEventKind::WeekendHappyHour, false, 14);
    let now = e.start_ms - 60_000;
    assert!(
        decide_octopus_tick(std::slice::from_ref(&e), &p, now, &store.site("site-a")).events[0]
            .commitment
            .is_none()
    );
    assert_eq!(
        decide_octopus_tick(std::slice::from_ref(&e), &p, now, &store.site("site-b")).events[0]
            .commitment,
        Some(EventCommitment::Book)
    );
    p.max_happy_hours_per_weekend = 0;
    assert!(
        decide_octopus_tick(std::slice::from_ref(&e), &p, now, &store.site("site-b")).events[0]
            .commitment
            .is_none()
    );
    p.max_happy_hours_per_weekend = 2;
    assert_eq!(
        decide_octopus_tick(std::slice::from_ref(&e), &p, now, &store.site("site-b")).events[0]
            .commitment,
        Some(EventCommitment::Book)
    );
}

#[tokio::test]
async fn octopus_isolation_cancellation_cleans_only_its_own_inverter_and_receipt() {
    let scratch = Scratch::new();
    let path = scratch.0.join("state.json");
    let store = OctopusStateStore::load(path.clone()).unwrap();
    let cache = Arc::new(RwLock::new(HashMap::new()));
    let e = event(FlexEventKind::WeekendHappyHour, true, 14);
    let now = e.start_ms - 60_000;
    let p = policy();
    let sa = Source::new(vec![e.clone()]);
    let sb = Source::new(vec![e.clone()]);
    let ca = Control::default();
    let cb = Control::default();
    assert!(tick("site-a", &p, &sa, &ca, &store, &cache, now)
        .await
        .failures
        .is_empty());
    assert!(tick("site-b", &p, &sb, &cb, &store, &cache, now)
        .await
        .failures
        .is_empty());
    let before = snapshot(&store, "site-b");
    let mut cancelled = e.clone();
    cancelled.joined = false;
    *sa.events.lock().unwrap() = Ok(vec![cancelled]);
    assert!(tick("site-a", &p, &sa, &ca, &store, &cache, now + 1)
        .await
        .failures
        .is_empty());
    assert!(ca.groups.lock().unwrap().is_empty());
    assert_eq!(ca.cleanups.lock().unwrap().len(), 1);
    assert_eq!(cb.groups.lock().unwrap().len(), 1);
    assert!(cb.cleanups.lock().unwrap().is_empty());
    assert_eq!(snapshot(&store, "site-b"), before);
    drop(store);
    let store = OctopusStateStore::load(path).unwrap();
    assert!(
        store.site("site-a")[&e.code]
            .happy_hour
            .as_ref()
            .unwrap()
            .cancelled
    );
    assert!(
        !store.site("site-b")[&e.code]
            .happy_hour
            .as_ref()
            .unwrap()
            .cancelled
    );
    assert!(tick("site-b", &p, &sb, &cb, &store, &cache, now + 2)
        .await
        .failures
        .is_empty());
    assert_eq!(cb.writes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn octopus_isolation_paid_meter_breaker_trip_cleanup_reset_and_restart_are_per_site() {
    let scratch = Scratch::new();
    let path = scratch.0.join("state.json");
    let store = OctopusStateStore::load(path.clone()).unwrap();
    let cache = Arc::new(RwLock::new(HashMap::new()));
    let e = event(FlexEventKind::SavingSessionTurnDown, true, 18);
    let mut p = policy();
    p.actions.saving_session_turn_down = FlexAction::ForceDischarge;
    let sa = Source::new(vec![e.clone()]);
    let sb = Source::new(vec![e.clone()]);
    let ca = Control::default();
    let cb = Control::default();
    for (id, source, control) in [("site-a", &sa, &ca), ("site-b", &sb, &cb)] {
        assert!(
            tick(id, &p, source, control, &store, &cache, e.start_ms - 60_000)
                .await
                .failures
                .is_empty()
        );
        let failures = money_breaker_tick_with_meter(
            id,
            &p,
            control,
            &store,
            None,
            &NotificationDispatcher::disabled(),
            &Telemetry::from_fields([("gridConsumption".into(), 0.0)]),
            e.start_ms,
        )
        .await;
        assert!(failures.is_empty(), "{failures:?}");
    }
    let before = snapshot(&store, "site-b");
    let failures = money_breaker_tick_with_meter(
        "site-a",
        &p,
        &ca,
        &store,
        None,
        &NotificationDispatcher::disabled(),
        &Telemetry::from_fields([("gridConsumption".into(), 0.3)]),
        e.start_ms + 60_000,
    )
    .await;
    assert!(failures.is_empty(), "{failures:?}");
    assert!(store.money_breaker("site-a").tripped);
    assert!(!store.money_breaker("site-b").tripped);
    assert_eq!(snapshot(&store, "site-b"), before);
    assert!(ca.groups.lock().unwrap().is_empty());
    assert_eq!(cb.groups.lock().unwrap().len(), 1);
    drop(store);
    let store = OctopusStateStore::load(path).unwrap();
    assert!(store.money_breaker("site-a").tripped);
    store.reset_money_breaker("site-b").unwrap();
    assert!(
        store.money_breaker("site-a").tripped,
        "resetting Site B must not rearm Site A"
    );
    let before = snapshot(&store, "site-b");
    store.reset_money_breaker("site-a").unwrap();
    assert_eq!(snapshot(&store, "site-b"), before);
}

#[tokio::test]
async fn octopus_isolation_hot_reload_restarts_only_the_changed_sites_tasks() {
    let scratch = Scratch::new();
    let mut sites = vec![];
    for id in ["site-a", "site-b"] {
        let mut p = policy();
        // Missing references fail before a request; the real supervisor still
        // creates its independent maintenance task set for each site.
        p.account_number = format!("${{BESS_ISOLATION_UNSET_ACCOUNT_{id}}}");
        p.state_path = scratch.0.join("state.json").to_string_lossy().into_owned();
        let mut s = site(id, id, p);
        s.inverters.clear();
        sites.push(s);
    }
    let supervisor = supervisor(sites.clone(), &scratch);
    supervisor.reconcile();
    let task_ids = |id: &str| {
        let running = supervisor.running.lock().unwrap();
        let task = &running.octopus[id];
        (
            task._handle.0.id(),
            task._watchdog.0.id(),
            task._breaker.0.id(),
        )
    };
    let before_a = task_ids("site-a");
    let before_b = task_ids("site-b");
    sites[0].octopus.as_mut().unwrap().target_soc_pct = Some(95.0);
    supervisor.commit_sites(sites.clone()).unwrap();
    assert_ne!(task_ids("site-a"), before_a);
    assert_eq!(task_ids("site-b"), before_b);
    supervisor.commit_sites(vec![sites.remove(1)]).unwrap();
    assert!(!supervisor
        .running
        .lock()
        .unwrap()
        .octopus
        .contains_key("site-a"));
    assert_eq!(task_ids("site-b"), before_b);
}

#[cfg(unix)]
#[test]
fn octopus_isolation_symlink_aliases_and_site_status_resolve_to_the_same_store() {
    let scratch = Scratch::new();
    let path = scratch.0.join("state.json");
    let mut a = policy();
    a.state_path = path.to_string_lossy().into_owned();
    let mut b = policy();
    b.state_path = scratch.0.join("alias.json").to_string_lossy().into_owned();
    let supervisor = supervisor(
        vec![site("site-a", "A", a), site("site-b", "B", b.clone())],
        &scratch,
    );
    let direct = supervisor
        .octopus_state_store(path.to_str().unwrap())
        .unwrap();
    direct
        .update_site("site-a", |events| {
            events.insert("same".into(), DurableOctopusEvent::default());
        })
        .unwrap();
    std::os::unix::fs::symlink(&path, &b.state_path).unwrap();
    let alias = supervisor.octopus_state_store(&b.state_path).unwrap();
    assert!(Arc::ptr_eq(&direct, &alias));
    assert!(Arc::ptr_eq(
        &direct,
        &supervisor.octopus_store_for_site("site-b").unwrap()
    ));
    alias
        .update_money_breaker("site-b", |breaker| breaker.tripped = true)
        .unwrap();
    assert!(supervisor.money_breaker_status("site-b").unwrap().tripped);
    assert!(!supervisor.money_breaker_status("site-a").unwrap().tripped);
}

#[tokio::test]
async fn octopus_isolation_inverter_write_failure_and_retry_state_do_not_affect_other_site() {
    let scratch = Scratch::new();
    let store = OctopusStateStore::load(scratch.0.join("state.json")).unwrap();
    let cache = Arc::new(RwLock::new(HashMap::new()));
    let e = event(FlexEventKind::FreeElectricity, false, 14);
    let now = e.start_ms - 60_000;
    let p = policy();
    let sa = Source::new(vec![e.clone()]);
    let sb = Source::new(vec![e.clone()]);
    let ca = Control {
        fail_writes: true,
        ..Default::default()
    };
    let cb = Control::default();
    // A scheduler failure is a durable standing status; the fetch itself can
    // still succeed. The write-failure ladder below is the authoritative check.
    assert!(
        tick("site-a", &p, &sa, &ca, &store, &cache, now)
            .await
            .fetch_succeeded
    );
    let before = snapshot(&store, "site-a");
    assert!(store.site("site-a")[&e.code].write_failure.is_some());
    assert!(tick("site-b", &p, &sb, &cb, &store, &cache, now)
        .await
        .failures
        .is_empty());
    assert_eq!(snapshot(&store, "site-a"), before);
    assert!(store.site("site-b")[&e.code].write_failure.is_none());
    assert_eq!(cb.writes.lock().unwrap().len(), 1);
    tick("site-a", &p, &sa, &ca, &store, &cache, now + 60_000).await;
    assert_eq!(
        *ca.attempts.lock().unwrap(),
        1,
        "only the failed site's write backs off"
    );
}

#[test]
fn octopus_isolation_concurrent_shared_file_updates_survive_reload() {
    let scratch = Scratch::new();
    let supervisor = supervisor(vec![], &scratch);
    let path = scratch.0.join("state.json");
    let a = supervisor
        .octopus_state_store(path.to_str().unwrap())
        .unwrap();
    let b = supervisor
        .octopus_state_store(scratch.0.join("./state.json").to_str().unwrap())
        .unwrap();
    std::thread::scope(|scope| {
        for (id, store) in [("site-a", a), ("site-b", b)] {
            scope.spawn(move || {
                for number in 0..20 {
                    store
                        .update_site(id, |events| {
                            events.insert(
                                format!("same-{number}"),
                                DurableOctopusEvent {
                                    joined: true,
                                    ..Default::default()
                                },
                            );
                        })
                        .unwrap();
                }
            });
        }
    });
    let store = OctopusStateStore::load(path).unwrap();
    assert_eq!(store.site("site-a").len(), 20);
    assert_eq!(store.site("site-b").len(), 20);
}

#[test]
fn octopus_isolation_bad_dedicated_state_file_does_not_disable_another_store() {
    let scratch = Scratch::new();
    let bad = scratch.0.join("bad.json");
    let good = scratch.0.join("good.json");
    std::fs::write(&bad, "broken JSON").unwrap();
    let mut a = policy();
    a.state_path = bad.to_string_lossy().into_owned();
    let mut b = policy();
    b.state_path = good.to_string_lossy().into_owned();
    let supervisor = supervisor(
        vec![site("site-a", "A", a), site("site-b", "B", b)],
        &scratch,
    );
    assert!(supervisor
        .octopus_state_store(bad.to_str().unwrap())
        .is_err());
    let store = supervisor
        .octopus_state_store(good.to_str().unwrap())
        .unwrap();
    store
        .update_site("site-b", |events| {
            events.insert("same".into(), DurableOctopusEvent::default());
        })
        .unwrap();
    assert!(supervisor
        .octopus_store_for_site("site-b")
        .unwrap()
        .site("site-b")
        .contains_key("same"));
    assert!(supervisor.octopus_store_for_site("site-a").is_none());
}

#[test]
fn octopus_isolation_atomic_write_never_uses_another_state_files_name_as_scratch() {
    let scratch = Scratch::new();
    let a_path = scratch.0.join("state.json");
    // This used to be the first store's fixed temporary path. It is a valid
    // independent state_path and must survive every write to the first file.
    let b_path = scratch.0.join("state.json.tmp");
    let a = OctopusStateStore::load(a_path.clone()).unwrap();
    let b = OctopusStateStore::load(b_path.clone()).unwrap();
    b.update_site("site-b", |events| {
        events.insert(
            "same".into(),
            DurableOctopusEvent {
                joined: true,
                ..Default::default()
            },
        );
    })
    .unwrap();
    let before = std::fs::read(&b_path).unwrap();
    a.update_site("site-a", |events| {
        events.insert("same".into(), DurableOctopusEvent::default());
    })
    .unwrap();
    assert_eq!(std::fs::read(&b_path).unwrap(), before);
    assert!(OctopusStateStore::load(a_path)
        .unwrap()
        .site("site-a")
        .contains_key("same"));
    assert!(OctopusStateStore::load(b_path).unwrap().site("site-b")["same"].joined);
}

#[test]
fn octopus_isolation_configuration_round_trip_preserves_both_strategies_and_references() {
    use crate::ports::{ConfigRepo, ConfigStore};
    let scratch = Scratch::new();
    let mut a = policy();
    a.api_key = "${OCTOPUS_API_Site_A}".into();
    a.account_number = "${OCTOPUS_ACCOUNT_Site_A}".into();
    a.supply_point = "${OCTOPUS_MPAN_Site_A}".into();
    a.auto_join = true;
    let mut b = policy();
    b.api_key = "${OCTOPUS_API_Site_B}".into();
    b.account_number = "${OCTOPUS_ACCOUNT_Site_B}".into();
    b.supply_point = "${OCTOPUS_MPAN_Site_B}".into();
    b.state_path = "config/octopus-state.site-b.json".into();
    b.actions.saving_session_turn_down = FlexAction::ForceDischarge;
    b.dry_run = true;
    b.charge_power_w = Some(1_000.0);
    b.target_soc_pct = Some(65.0);
    let sites = vec![
        site("site-a", "A", a.clone()),
        site("site-b", "B", b.clone()),
    ];
    let supervisor = supervisor(sites, &scratch);
    let file = crate::adapters::toml_config::TomlConfig {
        path: scratch.0.join("roundtrip.toml"),
    };
    file.save(&supervisor.snapshot()).unwrap();
    let reloaded = file.load().unwrap();
    assert_eq!(reloaded.sites[0].octopus.as_ref().unwrap(), &a);
    assert_eq!(reloaded.sites[1].octopus.as_ref().unwrap(), &b);
    assert_eq!(
        OctopusUnit::new(&reloaded.sites[0])
            .unwrap()
            .control
            .unwrap()
            .device_sn(),
        "A"
    );
    assert_eq!(
        OctopusUnit::new(&reloaded.sites[1])
            .unwrap()
            .control
            .unwrap()
            .device_sn(),
        "B"
    );
}


#[tokio::test]
async fn key_endpoint_reauthenticates_next_tick_and_setup_disconnect_reconcile() {
    use tower::ServiceExt;
    use axum::{body::Body, http::Request};
    use crate::adapters::rest_api::{routes_with_integration, octopus_integration::IntegrationRuntime};
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self,bytes:&[u8])->std::io::Result<usize>{self.0.lock().unwrap().extend_from_slice(bytes);Ok(bytes.len())}
        fn flush(&mut self)->std::io::Result<()>{Ok(())}
    }
    let captured=Arc::new(Mutex::new(vec![]));let output=captured.clone();
    let subscriber=tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).without_time().with_ansi(false)
        .with_writer(move||Capture(output.clone())).finish();
    let _capture=tracing::subscriber::set_default(subscriber);
    let scratch = Scratch::new();
    let mut p = policy(); p.api_key = String::new(); p.account_number = "A-00000011".into();
    p.auto_join = false; p.dry_run = true; p.state_path = scratch.0.join("receipts.json").to_string_lossy().into();
    let mut s = site("site-1", "Integration fixture", p.clone()); s.inverters.clear(); s.octopus = None;
    let requests = Arc::new(Mutex::new(vec![]));
    let mut supervisor = supervisor(vec![s.clone()], &scratch);
    let observed = requests.clone();
    supervisor.octopus_factory = Some(Arc::new(move |cfg, key| {
        let mut responses = vec![Ok(serde_json::json!({"data":{"obtainKrakenToken":{"token":"integration-fake-token","payload":{}}}}).to_string())];
        for _ in 0..12 { responses.extend([
            Ok(r#"{"data":{"freeEvents":{"edges":[]}}}"#.into()),
            Ok(r#"{"data":{"savingSessions":{"account":{"tokenBalance":2,"joinedEvents":[]},"events":[]}}}"#.into())]); }
        Ok(Arc::new(OctopusClient::offline_with_key(cfg,key.unwrap_or_default(),responses,observed.clone())))
    }));
    let supervisor = Arc::new(supervisor);
    supervisor.reconcile(); assert!(supervisor.running.lock().unwrap().octopus.is_empty());
    crate::adapters::site_secrets::set_key(&scratch.0.join("site-secrets.toml"),"site-1",Some(concat!("sk_live_", "FAKE000000000001"))).unwrap();
    s.octopus = Some(p); supervisor.commit_sites(vec![s]).unwrap();
    assert!(supervisor.running.lock().unwrap().octopus.contains_key("site-1"),"adding Octopus starts a task without restart");
    for _ in 0..100 { if supervisor.integration_health("site-1").last_ok_ms.is_some(){break;} tokio::task::yield_now().await; }
    assert!(supervisor.integration_health("site-1").last_ok_ms.is_some());
    let previous_id = supervisor.running.lock().unwrap().octopus["site-1"]._handle.0.id();
    let mut runtime = IntegrationRuntime::default();
    runtime.factory = Arc::new(|cfg,key| Ok(Arc::new(OctopusClient::offline_with_key(cfg,key,vec![
        Ok(r#"{"data":{"obtainKrakenToken":{"token":"candidate-token","payload":{}}}}"#.into()),
        Ok(r#"{"data":{"account":{"number":"A-00000011"}}}"#.into())],Arc::default()))));
    let router = routes_with_integration(supervisor.clone(),None,None,supervisor.clone(),
        Arc::new(crate::adapters::axle::AxleClientFactory),Arc::new(runtime))
        .layer(axum::Extension(crate::adapters::auth::AuthContext { identity:Some("owner@example.invalid".into()),
            role:crate::adapters::auth::Role::SiteOwner,scope:crate::adapters::auth::Scope::Sites(vec!["site-1".into()]),
            ingress:crate::adapters::auth::Ingress::Loopback,site_order:vec![] }));
    let response = router.clone().oneshot(Request::builder().method("PUT").uri("/api/plants/site-1/octopus/api-key")
        .header("content-type","application/json")
        .body(Body::from(serde_json::json!({
            "api_key": concat!("sk_live_", "FAKE000000000002"),
        }).to_string())).unwrap()).await.unwrap();
    assert_eq!(response.status(),axum::http::StatusCode::OK);
    use http_body_util::BodyExt;
    let body=response.into_body().collect().await.unwrap().to_bytes();
    assert!(!String::from_utf8_lossy(&body).contains(concat!("sk_live_", "FAKE000000000002")));
    assert_ne!(supervisor.running.lock().unwrap().octopus["site-1"]._handle.0.id(),previous_id);
    for _ in 0..100 { if requests.lock().unwrap().iter().any(|v|v["apiKey"]==concat!("sk_live_", "FAKE000000000002")){break;}tokio::task::yield_now().await; }
    let keys=requests.lock().unwrap().iter().filter_map(|v|v["apiKey"].as_str().map(str::to_owned)).collect::<Vec<_>>();
    assert_eq!(keys,vec![concat!("sk_live_", "FAKE000000000001"),concat!("sk_live_", "FAKE000000000002")],"the first tick on each client authenticates with its own key");
    assert!(!std::fs::read_to_string(scratch.0.join("sites.toml")).unwrap().contains("sk_live_"));
    supervisor.octopus_store_for_site("site-1").unwrap().update_site("site-1",|events| {
        events.insert("RETAINED-RECEIPT".into(),DurableOctopusEvent { end_ms:i64::MAX,joined:true,..Default::default() });
    }).unwrap();
    let receipts=std::fs::read(scratch.0.join("receipts.json")).ok();
    assert!(receipts.is_some(),"prove preservation of an actual durable receipt");
    let response=router.oneshot(Request::builder().method("DELETE").uri("/api/plants/site-1/octopus").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(),axum::http::StatusCode::OK);
    assert!(supervisor.running.lock().unwrap().octopus.is_empty(),"disconnect stops the task immediately");
    assert_eq!(std::fs::read(scratch.0.join("receipts.json")).ok(),receipts,"disconnect preserves receipts");
    assert!(crate::adapters::site_secrets::stored_key(Some(&scratch.0.join("site-secrets.toml")),"site-1").is_none());
    let logs=String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("api_key set") && logs.contains("api_key cleared"));
    assert!(logs.contains("owner@example.invalid"));
    for key in [concat!("sk_live_", "FAKE000000000001"),concat!("sk_live_", "FAKE000000000002")] { assert!(!logs.contains(key),"key leaked to a captured log"); }

}


#[tokio::test]
async fn failed_config_save_does_not_publish_a_new_octopus_site() {
    struct FailingStore;
    impl ConfigStore for FailingStore {
        fn save(&self,_:&AppConfig)->anyhow::Result<()>{Err(anyhow::anyhow!("injected save failure"))}
    }
    let scratch=Scratch::new();let mut supervisor=supervisor(vec![],&scratch);supervisor.store=Arc::new(FailingStore);
    let s=site("failed","Integration fixture",policy());
    assert!(supervisor.commit_sites(vec![s]).is_err());assert!(supervisor.snapshot().sites.is_empty());assert!(supervisor.running.lock().unwrap().octopus.is_empty());
}
