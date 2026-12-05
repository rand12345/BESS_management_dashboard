//! Port contract shared by the on-disk adapter and an InfluxDB HTTP fixture.
//! The mock supplies server aggregates and checks query shape and wire writes.
use super::{access_tracker::now_ms, influx::InfluxStore, sqlite::SqliteStore};
use crate::{
    domain::{
        cost::{EnergySlot, TariffRate, COUNTERS, SLOT_MS},
        Telemetry,
    },
    ports::*,
};
use axum::{
    extract::{Query, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

const SITE: &str = "site A";
const CHART: &str = "charted site";
const FIELD: &str = r#"cell mv,max="peak""#;

#[derive(Clone, Copy)]
struct Fixture {
    base: i64,
}

impl Fixture {
    fn new() -> Self {
        Self {
            base: now_ms().div_euclid(SLOT_MS) * SLOT_MS - 3 * SLOT_MS,
        }
    }

    fn seed(self, history: &dyn HistoryStore, access: &dyn AccessLog) {
        for (offset, pv, extra, pack) in [
            (1000, 10.0, Some(8.0), "pack"),
            (2000, 30.0, Some(12.0), "pack"),
            (62_000, 99.0, None, "another-pack"),
            (125_000, 50.0, None, "pack"),
        ] {
            let mut telemetry = Telemetry {
                pv_power_w: Some(pv),
                battery_soc_pct: Some(f64::NAN),
                inverter_power_w: Some(f64::INFINITY),
                status: BTreeMap::from([("currentFault".into(), r#"242 "Meter" \ lost"#.into())]),
                ..Default::default()
            };
            if let Some(extra) = extra {
                telemetry.extra.insert(FIELD.into(), extra);
            }
            history.record(HistPoint {
                site: CHART.into(),
                inverter: "inverter".into(),
                battery: Some(pack.into()),
                ts_ms: self.base + offset,
                telemetry,
                online: true,
            });
        }
        for (inverter, generation, meter2) in [
            ("one", [100.0, 102.0, 104.0, 106.0], [-4.0; 4]),
            ("two", [400.0, 400.5, 401.0, 401.5], [2.0, 2.0, 2.0, 14.0]),
        ] {
            for (index, (generation, meter2)) in generation.into_iter().zip(meter2).enumerate() {
                let mut telemetry = Telemetry::from_fields([
                    ("generation".into(), generation),
                    ("PVEnergyTotal".into(), generation),
                    ("meterPower2".into(), meter2),
                ]);
                if inverter == "one" && index % 2 == 0 {
                    telemetry.set("gridConsumption", 50.0 + index as f64);
                }
                history.record(HistPoint {
                    site: SITE.into(),
                    inverter: inverter.into(),
                    battery: None,
                    ts_ms: self.base + (2 * index as i64 + 1) * SLOT_MS / 4,
                    telemetry,
                    online: true,
                });
            }
        }
        for (i, site, active) in [(1, SITE, true), (2, SITE, false), (3, CHART, true)] {
            history.record_alert(AlertRecord {
                site: site.into(),
                device: "one".into(),
                code: "grid-loss".into(),
                severity: "warning".into(),
                message: r#"Meter "lost""#.into(),
                ts_ms: self.base + i,
                active,
            });
        }
        history.record_flex_audit(FlexAuditRecord {
            site: SITE.into(),
            event_code: "FREE,1".into(),
            action: "schedule_write".into(),
            outcome: "dry_run".into(),
            dry_run: true,
            details: r#"ForceCharge "planned""#.into(),
            ts_ms: self.base + 1,
        });
        for (i, outcome) in [(1, "denied"), (2, "ok"), (3, "ok")] {
            access.record_sign_in(SignInRecord {
                time_ms: self.base + i,
                email: "viewer@example.invalid".into(),
                outcome: outcome.into(),
                ip: "192.0.2.1".into(),
                country: "GB".into(),
                user_agent: r#"Browser "test""#.into(),
                session_ms: (outcome == "ok").then_some(self.base + i),
            });
        }
        for time_ms in [self.base + 3, self.base + 2] {
            access.record_seen(SeenRecord {
                time_ms,
                email: "viewer@example.invalid".into(),
                ip: "192.0.2.1".into(),
                country: "GB".into(),
            });
        }
    }

    fn slot(self) -> EnergySlot {
        EnergySlot {
            start_ms: self.base,
            imp_kwh: 1.0,
            exp_kwh: 0.2,
            load_kwh: 2.0,
            pv_kwh: 0.8,
            chg_kwh: 1.0,
            dis_kwh: 0.9,
            imp_source: "meter".into(),
            rate_p: None,
            export_rate_p: 12.5,
            offpeak: false,
            happy_hour: false,
            cost_p: None,
            baseline_p: None,
            solar_value_p: None,
            glitch: true,
            glitches: 1,
            happy_hour_start_ms: None,
            saving_sessions: 0,
        }
    }

    fn rate(self) -> TariffRate {
        TariffRate {
            direction: "import".into(),
            register: "day".into(),
            tariff_code: "fixture-code".into(),
            from_ms: self.base,
            to_ms: None,
            value_inc_vat: 22.5,
        }
    }
}

async fn contract(
    fixture: Fixture,
    history: &dyn HistoryStore,
    access: &dyn AccessLog,
    flush_samples: impl std::future::Future<Output = ()>,
) {
    let Fixture { base } = fixture;
    fixture.seed(history, access);
    flush_samples.await;

    let chart = SeriesQuery {
        site: CHART.into(),
        battery: Some("pack".into()),
        fields: [FIELD, "pv_power_w", "battery_soc_pct", "inverter_power_w"]
            .map(str::to_owned)
            .to_vec(),
        from_ms: base + 1000,
        to_ms: base + 125_000,
        window_s: 60,
    };
    let points = history.series(chart).await.unwrap();
    // InfluxQL GROUP BY time aligns to UTC boundaries, even for a partial
    // first window. fill(none) drops the empty minute; means ignore missing fields.
    assert_eq!(
        points
            .iter()
            .map(|p| (p.t, p.v.as_slice()))
            .collect::<Vec<_>>(),
        [
            (base, [Some(10.0), Some(20.0), None, None].as_slice()),
            (base + 120_000, [None, Some(50.0), None, None].as_slice()),
        ]
    );
    let stats = history
        .stats(
            CHART,
            Some("pack"),
            "pv_power_w",
            base + 1000,
            base + 125_000,
        )
        .await
        .unwrap();
    assert_eq!(
        (stats.min, stats.max, stats.mean, stats.last, stats.count),
        (Some(10.0), Some(50.0), Some(30.0), Some(50.0), 3)
    );

    let end = base + 2 * SLOT_MS - 1;
    let daily = history
        .daily_counter_totals(SITE, base, end, &["generation", "meterPower2", "missing"])
        .await
        .unwrap();
    // Derived from spread(counter) GROUP BY inverter and the negated trapezoid
    // integral in the InfluxDB float reducer. Sum the signed areas before clamping.
    assert_eq!(
        daily,
        BTreeMap::from([("generation".into(), 7.5), ("meterPower2".into(), 0.0)])
    );
    let slots = history
        .meter2_solar_slots(SITE, base, end + 1)
        .await
        .unwrap();
    assert_eq!(slots, BTreeMap::from([(base, 0.75), (base + SLOT_MS, 0.0)]));

    let events = history
        .alert_history(Some(SITE), base + 1, base + 2)
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        (
            events[0].ts_ms,
            events[0].active,
            events[0].message.as_str()
        ),
        (base + 2, false, r#"Meter "lost""#)
    );
    assert_eq!(
        (events[1].ts_ms, events[1].active, events[1].site.as_str()),
        (base + 1, true, SITE)
    );

    assert!(history.cost_ledger_enabled());
    history.prepare_cost_ledger().await.unwrap();
    let counters = history
        .cost_counters(SITE, base + SLOT_MS, base + 2 * SLOT_MS)
        .await
        .unwrap();
    let generation = COUNTERS
        .iter()
        .position(|field| *field == "PVEnergyTotal")
        .unwrap();
    let grid = COUNTERS
        .iter()
        .position(|field| *field == "gridConsumption")
        .unwrap();
    // The InfluxQL query includes the preceding slot, and takes each field's
    // last non-null point independently.
    assert_eq!(counters.len(), 2);
    assert!(counters.iter().all(|device| device.len() == 2
        && device[0].start_ms == base
        && device[1].start_ms == base + SLOT_MS));
    let mut values: Vec<_> = counters
        .iter()
        .map(|device| (device[0].counters[generation], device[0].counters[grid]))
        .collect();
    values.sort_by(|a, b| a.0.unwrap().total_cmp(&b.0.unwrap()));
    assert_eq!(values, [(Some(102.0), Some(50.0)), (Some(400.5), None)]);

    let mut slot = fixture.slot();
    history
        .write_energy_slots(
            SITE,
            &[
                slot.clone(),
                EnergySlot {
                    start_ms: base + SLOT_MS,
                    ..slot.clone()
                },
            ],
        )
        .await
        .unwrap();
    slot.imp_kwh = 3.0;
    history
        .write_energy_slots(SITE, std::slice::from_ref(&slot))
        .await
        .unwrap();
    assert_eq!(
        history
            .energy_slots(SITE, base, base + SLOT_MS)
            .await
            .unwrap(),
        vec![slot]
    );

    let mut rate = fixture.rate();
    history
        .write_tariff_rates(SITE, std::slice::from_ref(&rate))
        .await
        .unwrap();
    rate.value_inc_vat = 25.0;
    history
        .write_tariff_rates(SITE, std::slice::from_ref(&rate))
        .await
        .unwrap();
    assert_eq!(history.tariff_rates(SITE).await.unwrap(), vec![rate]);

    let sign_ins = access.sign_ins(base + 1, base + 3, 2).await.unwrap();
    assert_eq!(
        sign_ins
            .iter()
            .map(|e| (e.time_ms, e.session_ms))
            .collect::<Vec<_>>(),
        [(base + 3, Some(base + 3)), (base + 2, Some(base + 2))]
    );
    let seen = access.last_seen().await.unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        (seen[0].email.as_str(), seen[0].time_ms),
        ("viewer@example.invalid", base + 3)
    );
    history.shutdown().await.unwrap();
}

#[tokio::test]
async fn sqlite_history_contract() {
    let fixture = Fixture::new();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("history.db");
    let store = SqliteStore::open(path.clone(), "production", 400)
        .await
        .unwrap();
    contract(fixture, &store, &store, store.test_flush()).await;
    let db = rusqlite::Connection::open(path).unwrap();
    let audit: String = db
        .query_row("SELECT body FROM flex_audit", [], |r| r.get(0))
        .unwrap();
    let decision: FlexAuditRecord = serde_json::from_str(&audit).unwrap();
    assert_eq!(decision.details, r#"ForceCharge "planned""#);
    assert_eq!(decision.event_code, "FREE,1");
    assert!(decision.dry_run);
    let stored_status: String = db
        .query_row(
            "SELECT json_extract(status, '$.currentFault') FROM telemetry WHERE site=? LIMIT 1",
            [CHART],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored_status, r#"242 "Meter" \ lost"#);
}

#[derive(Clone)]
struct MockInflux {
    fixture: Fixture,
    writes: Arc<Mutex<Vec<(String, String)>>>,
}

async fn influx_write(
    State(mock): State<MockInflux>,
    Query(args): Query<HashMap<String, String>>,
    body: String,
) -> StatusCode {
    assert_eq!(args["precision"], "ms");
    mock.writes
        .lock()
        .unwrap()
        .push((args.get("rp").cloned().unwrap_or_default(), body));
    StatusCode::NO_CONTENT
}

fn series(columns: &[&str], values: Value) -> Value {
    json!({"columns": columns, "values": values})
}

async fn influx_query(
    State(mock): State<MockInflux>,
    Query(args): Query<HashMap<String, String>>,
) -> Json<Value> {
    let q = &args["q"];
    let Fixture { base } = mock.fixture;
    assert_eq!(args["epoch"], "ms");
    let rows = if q.starts_with("SHOW RETENTION POLICIES") {
        vec![series(&["name"], json!([["energy_forever"], ["audit_1y"]]))]
    } else if q.contains("time(60s) fill(none)") {
        assert!(q.contains(&format!(
            "battery='pack' AND site='{CHART}' AND time >= {}ms AND time <= {}ms",
            base + 1000,
            base + 125_000
        )));
        assert!(q.contains(r#"mean("cell mv,max=\"peak\"")"#));
        vec![series(
            &["time", FIELD, "pv_power_w"],
            json!([[base, 10.0, 20.0], [base + 120_000, null, 50.0]]),
        )]
    } else if q.starts_with("SELECT min(") {
        assert!(q.contains("last(\"pv_power_w\") AS last"));
        assert!(q.contains("battery='pack'"));
        vec![series(
            &["min", "max", "mean", "last", "count"],
            json!([[10.0, 50.0, 30.0, 50.0, 3]]),
        )]
    } else if q.contains("spread(") {
        assert!(
            q.contains(r#"spread("generation")"#) && q.contains(r#"-integral("meterPower2", 1h)"#)
        );
        assert!(q.ends_with("GROUP BY inverter"));
        // Mixed Influx aggregates may be returned in separate rows and with varying column order.
        vec![
            series(
                &["time", "generation", "meterPower2"],
                json!([[0, null, 3.0], [base, 6.0, null]]),
            ),
            series(
                &["time", "meterPower2", "generation"],
                json!([[base, null, 1.5], [0, -3.0, null]]),
            ),
        ]
    } else if q.contains("AS \"solar_kwh\"") {
        assert!(q.contains("instance='production'") && q.ends_with("GROUP BY inverter,time(30m)"));
        vec![
            series(
                &["time", "solar_kwh"],
                json!([[base, 1.5], [base + SLOT_MS, 1.5]]),
            ),
            series(
                &["time", "solar_kwh"],
                json!([[base, -0.75], [base + SLOT_MS, -2.25]]),
            ),
        ]
    } else if q.contains("FROM alerts") {
        assert!(
            q.contains(&format!("site='{SITE}'")) && q.ends_with("ORDER BY time DESC LIMIT 1000")
        );
        vec![series(
            &[
                "time", "site", "device", "code", "severity", "message", "active",
            ],
            json!([
                [
                    base + 2,
                    SITE,
                    "one",
                    "grid-loss",
                    "warning",
                    r#"Meter "lost""#,
                    false
                ],
                [
                    base + 1,
                    SITE,
                    "one",
                    "grid-loss",
                    "warning",
                    r#"Meter "lost""#,
                    true
                ],
            ]),
        )]
    } else if q.contains("last(\"PVEnergyTotal\")") {
        assert!(q.contains(&format!(
            "time >= {base}ms AND time < {}ms",
            base + 2 * SLOT_MS
        )));
        assert!(q.ends_with("GROUP BY inverter,time(30m) fill(none)"));
        vec![
            series(
                &["time", "PVEnergyTotal", "gridConsumption"],
                json!([[base, 102.0, 50.0], [base + SLOT_MS, 106.0, 52.0]]),
            ),
            series(
                &["time", "PVEnergyTotal"],
                json!([[base, 400.5], [base + SLOT_MS, 401.5]]),
            ),
        ]
    } else if q.contains("\"energy_forever\".\"energy_30m\"") {
        assert!(
            q.contains("instance='production'")
                && q.contains(&format!("time < {}ms", base + SLOT_MS))
        );
        let mut slot = mock.fixture.slot();
        slot.imp_kwh = 3.0;
        let mut obj = serde_json::to_value(slot)
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        let time = obj.remove("start_ms").unwrap();
        obj.insert("time".into(), time);
        // Influx stores an explicit priced flag and sentinel for missing values.
        obj.insert("priced".into(), json!(false));
        obj.insert("rate_p".into(), json!(0.0));
        obj.insert("happy_hour_start_ms".into(), json!(0));
        vec![
            json!({"columns": obj.keys().collect::<Vec<_>>(), "values": [obj.values().collect::<Vec<_>>()]}),
        ]
    } else if q.contains("\"energy_forever\".\"tariff_rates\"") {
        assert!(q.contains("direction,register,tariff_code,value_inc_vat,valid_to_ms"));
        vec![series(
            &[
                "time",
                "direction",
                "register",
                "tariff_code",
                "value_inc_vat",
                "valid_to_ms",
            ],
            json!([[base, "import", "day", "fixture-code", 25.0, i64::MAX]]),
        )]
    } else if q.contains("\"audit_1y\".\"user_sign_in\"") {
        assert!(q.ends_with("ORDER BY time DESC LIMIT 2"));
        vec![series(
            &["time", "email", "outcome", "session_ms"],
            json!([
                [base + 3, "viewer@example.invalid", "ok", base + 3],
                [base + 2, "viewer@example.invalid", "ok", base + 2],
            ]),
        )]
    } else if q.contains("\"audit_1y\".\"user_seen\"") {
        assert!(q.ends_with("GROUP BY email"));
        vec![
            json!({"tags": {"email": "viewer@example.invalid"}, "columns": ["last_seen_ms"], "values": [[base + 3]]}),
        ]
    } else {
        panic!("Unexpected InfluxQL: {q}");
    };
    Json(json!({"results": [{"series": rows}]}))
}

#[tokio::test]
async fn influx_history_contract() {
    let fixture = Fixture::new();
    let writes = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/write", axum::routing::post(influx_write))
        .route("/query", get(influx_query))
        .with_state(MockInflux {
            fixture,
            writes: writes.clone(),
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = InfluxStore::new(format!("http://{address}"), "fixture", "production");
    super::influx::access_store::prepare(&store).await.unwrap();
    contract(fixture, &store, &store, std::future::ready(())).await;
    server.abort();

    let writes = writes.lock().unwrap();
    let contains = |policy: &str, text: &str| {
        writes
            .iter()
            .any(|(rp, body)| rp == policy && body.contains(text))
    };
    assert!(contains("", r#"cell\ mv\,max\="peak"=8.0"#));
    assert!(contains(
        "",
        r#"status_currentFault="242 \"Meter\" \\ lost""#
    ));
    assert!(!contains("", "battery_soc_pct="));
    assert!(!contains("", "inverter_power_w="));
    assert!(contains(
        "",
        r#"event_code=FREE\,1,action=schedule_write,outcome=dry_run dry_run=true,details="ForceCharge \"planned\"""#
    ));
    assert!(contains("", "active=false"));
    assert!(contains("energy_forever", "imp_kwh=3"));
    assert!(contains("energy_forever", "value_inc_vat=25"));
    assert!(contains("audit_1y", "session_ms="));
    assert!(contains("audit_1y", "seen_ms="));
}
