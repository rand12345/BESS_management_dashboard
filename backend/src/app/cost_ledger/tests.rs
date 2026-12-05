use super::*;
use crate::adapters::cost_octopus::{self, CostHttp, CostInputs};
use crate::ports::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Mutex;

pub fn fixture(name: &str) -> Value {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cost");
    serde_json::from_str(&std::fs::read_to_string(root.join(name)).unwrap()).unwrap()
}
pub fn window() -> (i64, i64) {
    let v = fixture("expected.json");
    (
        cost_octopus::timestamp(&v["window_utc"][0]).unwrap(),
        cost_octopus::timestamp(&v["window_utc"][1]).unwrap(),
    )
}
pub fn fixture_site(id: &str) -> Site {
    let mut v = json!({"id":id,"name":if id == "site-a" {"Site A"} else if id == "site-b" {"Site B"} else {id},"inverters":[]});
    if matches!(id, "site-a" | "site-b") {
        v["octopus"] = json!({"api_key":"${COST_TEST_KEY}","account_number":"${COST_TEST_ACCOUNT}","supply_point":"${COST_TEST_MPAN}"});
    }
    serde_json::from_value(v).unwrap()
}

pub struct FixtureHttp {
    pub site: String,
    pub calls: Mutex<Vec<(String, bool)>>,
}
impl FixtureHttp {
    pub fn new(site: &str) -> Self {
        Self {
            site: site.into(),
            calls: Mutex::default(),
        }
    }
}

#[test]
fn event_membership_confirmation_and_end_boundaries() {
    let (from, to) = window();
    let history = FixtureHistory::real();
    let windows = TariffConfig::default();
    let mut slots = counter_slots(&history.counters["site-a"][0], from, to);
    let event = CostEvent {
        start_ms: from,
        end_ms: from + SLOT_MS,
        happy_hour: true,
        joined: true,
        confirmed: true,
        cancelled: false,
    };
    for (joined, confirmed, cancelled, free) in [
        (true, true, false, true),
        (false, true, false, false),
        (true, false, false, false),
        (true, true, true, false),
    ] {
        let e = CostEvent {
            joined,
            confirmed,
            cancelled,
            ..event.clone()
        };
        let mut s = slots[0].clone();
        price_slot(&mut s, &[], &BTreeMap::new(), &[e], &windows, true);
        assert_eq!(s.happy_hour, free);
    }
    let sessions = vec![
        CostEvent {
            start_ms: from - SLOT_MS,
            end_ms: from,
            happy_hour: false,
            joined: true,
            confirmed: false,
            cancelled: false,
        },
        CostEvent {
            start_ms: from,
            end_ms: from + SLOT_MS,
            happy_hour: false,
            joined: false,
            confirmed: false,
            cancelled: false,
        },
        CostEvent {
            start_ms: to - SLOT_MS,
            end_ms: to,
            happy_hour: false,
            joined: true,
            confirmed: false,
            cancelled: false,
        },
    ];
    for s in &mut slots {
        price_slot(s, &[], &BTreeMap::new(), &sessions, &windows, true);
    }
    let r = aggregate(&slots, &[], None, true, from, to, to).unwrap();
    assert_eq!(r.saving_sessions, 1);
    assert_eq!(r.happy_hours, 0);
    assert_eq!(r.coverage.priced, 0);
    assert!(crate::domain::cost_prompt::cost_prompt(&r, "Home").is_none());
}
#[async_trait]
impl CostHttp for FixtureHttp {
    async fn get(
        &self,
        path: &str,
        _params: &[(String, String)],
        auth: bool,
    ) -> Result<Value, String> {
        self.calls.lock().unwrap().push((path.into(), auth));
        if path.contains("/accounts/") {
            let tariff = if self.site == "site-a" {
                "E-1R-IOG-SMB-VAR-24-10-29-D"
            } else {
                "E-1R-INTELLI-VAR-24-10-29-D"
            };
            return Ok(
                json!({"properties":[{"electricity_meter_points":[{"mpan":"fakeMPAN","is_export":false,"meters":[{"serial_number":"emptySerial"},{"serial_number":"fakeSerial"}],"agreements":[{"tariff_code":tariff,"valid_from":"2026-07-01T00:00:00Z","valid_to":null}]}]}]}),
            );
        }
        if path.contains("/consumption/") {
            if path.contains("emptySerial") {
                return Ok(json!({"results":[],"next":null}));
            }
            let mut rows = Vec::new();
            for (start, kwh) in fixture("meter_import.json")["sites"][&self.site]
                .as_object()
                .unwrap()
            {
                let t = cost_octopus::timestamp(&json!(start)).unwrap();
                let end = chrono::DateTime::from_timestamp_millis(t + SLOT_MS)
                    .unwrap()
                    .to_rfc3339();
                rows.push(json!({"interval_start":start,"interval_end":end,"consumption":kwh}));
            }
            return Ok(json!({"results":rows,"next":null}));
        }
        assert!(!auth, "public rate requests never carry credentials");
        Ok(if path.contains("IOG-SMB") {
            if path.contains("standard-unit") {
                json!({"results":[],"next":null})
            } else if path.contains("/day-") {
                fixture("rates_site_a_day.json")
            } else {
                fixture("rates_site_a_night.json")
            }
        } else {
            fixture("rates_site_b_std.json")
        })
    }
}

#[derive(Default)]
pub struct FixtureHistory {
    pub prepare_gate: Option<Arc<tokio::sync::Notify>>,
    pub counters: BTreeMap<String, Vec<Vec<CounterRow>>>,
    pub meter2: BTreeMap<i64, f64>,
    pub slots: Mutex<BTreeMap<(String, i64), EnergySlot>>,
    pub rates: Mutex<BTreeMap<String, Vec<TariffRate>>>,
    pub writes: Mutex<u64>,
}
impl FixtureHistory {
    pub fn real() -> Self {
        let mut out = Self::default();
        for (site, v) in fixture("telemetry_30m.json")["sites"].as_object().unwrap() {
            let rows = v["values"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| CounterRow {
                    start_ms: r[0].as_i64().unwrap(),
                    counters: std::array::from_fn(|i| r[i + 1].as_f64()),
                })
                .collect();
            out.counters.insert(site.clone(), vec![rows]);
        }
        out
    }
}
#[async_trait]
impl HistoryStore for FixtureHistory {
    async fn prepare_cost_ledger(&self) -> Result<(), String> {
        if let Some(gate) = &self.prepare_gate {
            gate.notified().await;
        }
        Ok(())
    }
    fn cost_ledger_enabled(&self) -> bool {
        true
    }
    fn record(&self, _: HistPoint) {}
    fn record_alert(&self, _: AlertRecord) {}
    fn record_flex_audit(&self, _: FlexAuditRecord) {}
    async fn series(&self, _: SeriesQuery) -> Result<Vec<SeriesPoint>, String> {
        Ok(vec![])
    }
    async fn stats(
        &self,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: i64,
        _: i64,
    ) -> Result<FieldStats, String> {
        Ok(FieldStats::default())
    }
    async fn alert_history(
        &self,
        _: Option<&str>,
        _: i64,
        _: i64,
    ) -> Result<Vec<AlertRecord>, String> {
        Ok(vec![])
    }
    async fn cost_counters(
        &self,
        site: &str,
        from: i64,
        to: i64,
    ) -> Result<Vec<Vec<CounterRow>>, String> {
        Ok(self
            .counters
            .get(site)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|g| {
                g.into_iter()
                    .filter(|r| r.start_ms >= from - SLOT_MS && r.start_ms < to)
                    .collect()
            })
            .collect())
    }
    async fn meter2_solar_slots(&self, _site: &str, from: i64, to: i64) -> Result<BTreeMap<i64, f64>, String> {
        Ok(self.meter2.range(from..to).map(|(&t, &v)| (t, v)).collect())
    }
    async fn energy_slots(
        &self,
        site: &str,
        from: i64,
        to: i64,
    ) -> Result<Vec<EnergySlot>, String> {
        Ok(self
            .slots
            .lock()
            .unwrap()
            .iter()
            .filter(|((s, t), _)| s == site && *t >= from && *t < to)
            .map(|(_, v)| v.clone())
            .collect())
    }
    async fn write_energy_slots(&self, site: &str, slots: &[EnergySlot]) -> Result<(), String> {
        *self.writes.lock().unwrap() += slots.len() as u64;
        for s in slots {
            self.slots
                .lock()
                .unwrap()
                .insert((site.into(), s.start_ms), s.clone());
        }
        Ok(())
    }
    async fn tariff_rates(&self, site: &str) -> Result<Vec<TariffRate>, String> {
        Ok(self
            .rates
            .lock()
            .unwrap()
            .get(site)
            .cloned()
            .unwrap_or_default())
    }
    async fn write_tariff_rates(&self, site: &str, rates: &[TariffRate]) -> Result<(), String> {
        self.rates
            .lock()
            .unwrap()
            .insert(site.into(), rates.to_vec());
        Ok(())
    }
}

pub struct FixtureState {
    pub events: Mutex<Vec<CostEvent>>,
}
impl FixtureState {
    fn real(site: &str) -> Self {
        Self {
            events: Mutex::new(
                fixture("happy_hours.json")["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["site"] == site)
                    .map(|e| CostEvent {
                        start_ms: e["start_ms"].as_i64().unwrap(),
                        end_ms: e["end_ms"].as_i64().unwrap(),
                        happy_hour: true,
                        joined: e["joined"].as_bool().unwrap(),
                        confirmed: e["confirmed"].as_bool().unwrap(),
                        cancelled: e["cancelled"].as_bool().unwrap(),
                    })
                    .collect(),
            ),
        }
    }
}
impl LedgerEvents for FixtureState {
    fn snapshot(&self, _: &str) -> Vec<CostEvent> {
        self.events.lock().unwrap().clone()
    }
}
pub struct FixtureSource {
    inputs: CostInputs,
}
#[async_trait]
impl FlexEventSource for FixtureSource {
    fn capabilities(&self) -> crate::ports::ProviderCapabilities {
        crate::ports::ProviderCapabilities { has_tariffs: true, ..Default::default() }
    }

    async fn events(&self) -> Result<Vec<crate::domain::FlexEvent>, String> {
        Ok(vec![])
    }
    async fn join(&self, _: &str) -> Result<(), FlexMutationError> {
        panic!("ledger cannot book")
    }
    async fn book(&self, _: &str) -> Result<(), FlexMutationError> {
        panic!("ledger cannot book")
    }
    async fn cost_inputs(&self, _: i64, _: i64, _: i64) -> Result<CostInputs, String> {
        Ok(self.inputs.clone())
    }
}

pub async fn golden_report(site: &str, meter: bool) -> CostReport {
    let (from, to) = window();
    let history = Arc::new(FixtureHistory::real());
    let config = fixture_site(site);
    let source = if config.octopus.is_some() {
        let mut inputs = cost_octopus::fetch_inputs(
            &FixtureHttp::new(site),
            "fakeAccount",
            "fakeMPAN",
            from - 90 * DAY_MS,
            to + DAY_MS,
            from,
        )
        .await
        .unwrap();
        if !meter {
            inputs.meter.clear();
        }
        Some(Arc::new(FixtureSource { inputs }) as Arc<dyn FlexEventSource>)
    } else {
        None
    };
    let mut job = LedgerJob::new(
        config.clone(),
        history.clone(),
        source,
        Some(Arc::new(FixtureState::real(site))),
    );
    job.initialise().await.unwrap();
    job.refresh(to).await.unwrap();
    job.fill(from, to).await.unwrap();
    let slots = history.energy_slots(site, from, to).await.unwrap();
    aggregate(
        &slots,
        &job.rates,
        config.tariff.as_ref(),
        config.octopus.is_some(),
        from,
        to,
        to,
    )
    .unwrap()
}

#[tokio::test]
async fn golden_all_sites_both_modes_every_expected_figure() {
    let expected = fixture("expected.json");
    for mode in ["foxess_only", "meter_import"] {
        for site in ["site-a", "site-b", "site-c", "site-d"] {
            let r = golden_report(site, mode == "meter_import").await;
            let got = serde_json::to_value(&r).unwrap();
            let want = expected[mode]
                .get(site)
                .unwrap_or(&expected["foxess_only"][site]);
            for (key, value) in want.as_object().unwrap() {
                let mapped = match key.as_str() {
                    "hh_kwh" => "happy_hour_kwh",
                    "hh_p" => "happy_hour_value_p",
                    "hh_n" => "happy_hours",
                    "sessions" => "saving_sessions",
                    other => other,
                };
                if let Some(v) = value.as_f64() {
                    let actual = got[mapped]
                        .as_f64()
                        .unwrap_or_else(|| panic!("{mode}/{site}/{key} missing: {got}"));
                    assert!(
                        (actual - v).abs() <= 0.01,
                        "{mode}/{site}/{key}: {actual} != {v}"
                    );
                } else {
                    assert_eq!(&got[mapped], value, "{mode}/{site}/{key}");
                }
            }
            assert_eq!(r.coverage.present, 96);
            assert_eq!(r.coverage.expected, 96);
            assert_eq!(
                r.coverage.meter,
                if mode == "meter_import" && r.connected {
                    96
                } else {
                    0
                }
            );
            if !r.connected {
                assert!(r.actual_p.is_none());
                assert!(r.baseline_p.is_none());
            }
            println!(
                "GOLDEN {mode}/{site}: 96 slots; every expected figure within 0.01; saving_p={:?}",
                r.saving_p
            );
        }
    }
}

#[tokio::test]
async fn idempotent_meter_replacement_and_happy_hour_cancellation() {
    let (from, to) = window();
    let history = Arc::new(FixtureHistory::real());
    let state = Arc::new(FixtureState::real("site-a"));
    let inputs = cost_octopus::fetch_inputs(
        &FixtureHttp::new("site-a"),
        "fakeAccount",
        "fakeMPAN",
        from,
        to + DAY_MS,
        from,
    )
    .await
    .unwrap();
    let mut job = LedgerJob::new(
        fixture_site("site-a"),
        history.clone(),
        Some(Arc::new(FixtureSource { inputs })),
        Some(state.clone()),
    );
    job.initialise().await.unwrap();
    job.rates = job
        .source
        .as_ref()
        .unwrap()
        .cost_inputs(from, to, from)
        .await
        .unwrap()
        .rates;
    assert_eq!(job.fill(from, to).await.unwrap(), 96);
    let writes = *history.writes.lock().unwrap();
    assert_eq!(job.fill(from, to).await.unwrap(), 0);
    assert_eq!(*history.writes.lock().unwrap(), writes);
    job.refresh(to).await.unwrap();
    job.recompute(from, to, &job.event_snapshot())
        .await
        .unwrap();
    let slots = history.energy_slots("site-a", from, to).await.unwrap();
    assert_eq!(slots.len(), 96);
    assert!(slots.iter().all(|s| s.imp_source == "meter"));
    let actual: f64 = slots.iter().filter_map(|s| s.cost_p).sum();
    assert!((actual - 559.8423).abs() < 0.01);
    let writes = *history.writes.lock().unwrap();
    job.recompute(from, to, &job.event_snapshot())
        .await
        .unwrap();
    assert_eq!(*history.writes.lock().unwrap(), writes);
    state.events.lock().unwrap()[0].cancelled = true;
    job.tick(to, false).await.unwrap();
    let updated = history.energy_slots("site-a", from, to).await.unwrap();
    assert_eq!(updated.len(), 96);
    assert!(!updated.iter().any(|s| s.happy_hour));
    assert!(
        (updated.iter().filter_map(|s| s.cost_p).sum::<f64>() - actual - 449.6806).abs() < 0.01
    );
}

#[test]
fn backfill_bounds_completed_slots_only() {
    let (from, to) = backfill_bounds(100 * DAY_MS + 12345);
    assert_eq!(to, 100 * DAY_MS);
    assert_eq!(from, 10 * DAY_MS);
    assert_eq!((to - from) / SLOT_MS, 4320);
}

#[test]
fn glitches_missing_buckets_and_per_inverter_deltas() {
    let a = CounterRow {
        start_ms: 0,
        counters: [Some(20.0); 6],
    };
    let mut b = CounterRow {
        start_ms: SLOT_MS,
        counters: [Some(21.0); 6],
    };
    b.counters[0] = Some(19.0);
    b.counters[3] = Some(36.0);
    let s = counter_slots(&[a.clone(), b.clone()], SLOT_MS, 2 * SLOT_MS);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].glitches, 2);
    assert_eq!(s[0].imp_kwh, 0.0);
    assert_eq!(s[0].pv_kwh, 0.0);
    assert_eq!(s[0].load_kwh, 1.0);
    b.start_ms = 2 * SLOT_MS;
    assert!(counter_slots(&[a.clone(), b.clone()], 0, 4 * SLOT_MS).is_empty());
    b.start_ms = SLOT_MS;
    b.counters[2] = None;
    assert!(counter_slots(&[a, b], 0, 4 * SLOT_MS).is_empty());
}

#[test]
fn windows_validation_dst_and_neighbourhood_rule() {
    let cfg = TariffConfig::default();
    for stamp in [
        "2026-10-25T00:30:00Z",
        "2026-10-25T01:30:00Z",
        "2026-10-25T05:00:00Z",
        "2026-10-24T22:30:00Z",
    ] {
        assert!(
            cfg.is_offpeak(cost_octopus::timestamp(&json!(stamp)).unwrap()),
            "{stamp}"
        );
    }
    assert!(!cfg.is_offpeak(cost_octopus::timestamp(&json!("2026-10-25T05:30:00Z")).unwrap()));
    for windows in [
        vec!["24:00-05:30"],
        vec!["3:30-05:30"],
        vec!["23:60-05:30"],
        vec!["00:00-00:00"],
        vec!["23:30-05:30"; 5],
    ] {
        assert!(TariffConfig {
            offpeak: windows.into_iter().map(str::to_owned).collect()
        }
        .validate()
        .is_err());
    }
    let rates = vec![
        TariffRate {
            direction: "import".into(),
            register: "standard".into(),
            tariff_code: "E-1R-TEST-D".into(),
            from_ms: -DAY_MS,
            to_ms: None,
            value_inc_vat: 10.0,
        },
        TariffRate {
            direction: "import".into(),
            register: "standard".into(),
            tariff_code: "E-1R-TEST-D".into(),
            from_ms: 12 * 3_600_000,
            to_ms: Some(13 * 3_600_000),
            value_inc_vat: 30.0,
        },
    ];
    assert!(is_offpeak(&rates, 0, &cfg));
    assert!(!is_offpeak(&rates, -SLOT_MS, &cfg));
}

#[tokio::test]
async fn product_code_fallback_and_multiple_meters() {
    assert_eq!(
        cost_octopus::product_code("E-1R-INTELLI-VAR-24-10-29-D").unwrap(),
        "INTELLI-VAR-24-10-29"
    );
    assert_eq!(
        cost_octopus::product_code("E-1R-IOG-SMB-VAR-24-10-29-D").unwrap(),
        "IOG-SMB-VAR-24-10-29"
    );
    assert!(cost_octopus::product_code("../bad").is_err());
    let (from, to) = window();
    let http = FixtureHttp::new("site-a");
    let inputs = cost_octopus::fetch_inputs(&http, "fakeAccount", "fakeMPAN", from, to, from)
        .await
        .unwrap();
    assert_eq!(inputs.meter.len(), 96);
    assert!(inputs.rates.iter().any(|r| r.register == "day"));
    assert!(inputs.rates.iter().any(|r| r.register == "night"));
    let calls = http.calls.lock().unwrap();
    assert!(calls.iter().any(|(p, _)| p.contains("emptySerial")));
    assert!(calls.iter().any(|(p, _)| p.contains("fakeSerial")));
    assert_eq!(
        calls
            .iter()
            .filter(|(p, _)| p.contains("/accounts/"))
            .count(),
        1
    );
}

#[test]
fn period_labels_all_branches() {
    let now = 1000 * DAY_MS;
    for (hours, end, label) in [
        (24, now, "the last 24 hours"),
        (23, now, "the last 24 hours"),
        (25, now, "the last 24 hours"),
        (168, now, "the last week"),
        (720, now, "the last 30 days"),
        (12, now, "the last 12 hours"),
        (48, now, "the last 2 days"),
        (48, now - 2 * DAY_MS, "the selected 2 days"),
        (3, now - 2 * DAY_MS, "the selected 1 day"),
        (24, now - 3_600_000, "the last 24 hours"),
        (24, now - 3_600_001, "the selected 1 day"),
    ] {
        assert_eq!(period_label(end - hours * 3_600_000, end, now), label);
    }
}

#[tokio::test]
async fn exact_prompts_from_expected_fixtures() {
    let expected = fixture("expected.json");
    for mode in ["foxess_only", "meter_import"] {
        for site in ["site-a", "site-b", "site-c", "site-d"] {
            let report = golden_report(site, mode == "meter_import").await;
            let e = expected[mode]
                .get(site)
                .unwrap_or(&expected["foxess_only"][site]);
            let f = |k: &str| e[k].as_f64().unwrap();
            let name = fixture_site(site).name;
            let actual = crate::domain::cost_prompt::cost_prompt(&report, &name).unwrap();
            let want = if report.connected {
                let solar_line = if f("solar_value_p") != 0.0 {
                    format!(
                        "- Of the saving, solar used in the home ({:.1} kWh) was worth £{:.2}\n",
                        f("solar_used"),
                        f("solar_value_p") / 100.0
                    )
                } else {
                    String::new()
                };
                let hh_line = if f("hh_n") > 0.0 {
                    format!("- Of the saving, 1 free-electricity Octopus Happy Hour booked was worth £{:.2} ({:.1} kWh imported free)\n",f("hh_p")/100.0,f("hh_kwh"))
                } else {
                    String::new()
                };
                format!("You write a short summary of a home solar and battery system's cost performance for its owner.\nRules: use only the figures given. Lead with the money saved. Do not estimate, recalculate, compare with other periods, or give advice. Write 3 short sentences in plain British English, no headings or lists. Use £ and p as given.\nStart the first sentence with 'In the last 2 days,'. Never write dates or date ranges.\nSentence 1: the saving in pounds and as a percentage. Sentence 2: how much of it came from solar, from the battery storing off-peak energy, and from free Octopus Happy Hours if listed. Sentence 3: the share bought off-peak and the average price per kWh compared with the peak rate.\n\nSite: {name}\nPeriod: the last 2 days\n\nTariff: Intelligent Octopus Go, off-peak {:.2}p/kWh, peak {:.2}p/kWh\nFigures:\n- Home used {:.1} kWh; without solar and battery it would have cost £{:.2}\n- Electricity actually bought cost £{:.2}\n- Saving: £{:.2} ({:.1} % of the cost without solar and battery)\n{solar_line}- Of the saving, storing cheap off-peak energy in the battery for peak times was worth £{:.2} (after battery losses); {:.1} kWh was supplied from the battery during peak hours\n{hh_line}- {:.1} % of the {:.1} kWh bought from the grid was at the off-peak rate or free\n- Average price per kWh used in the home: {:.1}p (current peak rate {:.1}p)",f("off_rate"),f("peak_rate"),f("load"),f("baseline_p")/100.0,f("actual_p")/100.0,f("saving_p")/100.0,100.0*f("saving_p")/f("baseline_p"),f("battery_value_p")/100.0,f("dis_peak"),100.0*(f("imp_off")+f("hh_kwh"))/f("imp"),f("imp"),f("actual_p")/f("load"),f("peak_rate"))
            } else {
                let solar = if f("pv") > 0.0 {
                    format!("- Solar used in the home: {:.1} kWh", f("solar_used"))
                } else {
                    "- No solar generation recorded".into()
                };
                format!("You write a short summary of a home solar and battery system's cost performance for its owner.\nRules: use only the figures given. Do not estimate, recalculate, compare with other periods, or give advice. Write 3 short sentences in plain British English, no headings or lists. Use £ and p as given.\nStart the first sentence with 'In the last 2 days,'. Never write dates or date ranges.\nSentence 1: the share of grid electricity bought off-peak versus peak. Sentence 2: what share of the home's peak-time use the battery supplied. Sentence 3: solar use, or that none was recorded. Mention that the tariff is not connected so costs are not shown.\n\nSite: {name}\nPeriod: the last 2 days\n\nTariff: not connected, so costs are unavailable. Off-peak is assumed to be 23:30–05:30.\nFigures:\n- {:.1} % of the {:.1} kWh bought from the grid was off-peak; {:.1} % was at peak times\n- Home used {:.1} kWh in total, of which {:.1} kWh was at peak times\n- The battery supplied {:.1} kWh of the peak-time use ({:.1} %)\n{solar}\nDo not mention money, pounds or savings. Never say energy was 'saved'; the battery 'supplied' energy.",100.0*f("imp_off")/f("imp"),f("imp"),100.0*(1.0-f("imp_off")/f("imp")),f("load"),f("load_peak"),f("dis_peak").min(f("load_peak")),100.0*f("dis_peak").min(f("load_peak"))/f("load_peak"))
            };
            assert_eq!(actual, want, "{mode}/{site}");
            if let Ok(dir) = std::env::var("COST_TEST_PROMPT_OUTPUT") {
                std::fs::write(
                    std::path::Path::new(&dir).join(format!("prompt-{mode}-{site}.json")),
                    serde_json::to_string(&actual).unwrap(),
                )
                .unwrap();
            }
            // A tiny deterministic regex-equivalent scanner avoids a new crate.
            for month in [
                "january",
                "february",
                "march",
                "april",
                "may",
                "june",
                "july",
                "august",
                "september",
                "october",
                "november",
                "december",
                "2026-",
            ] {
                assert!(
                    !actual
                        .to_lowercase()
                        .split(|c: char| !c.is_alphanumeric() && c != '-')
                        .any(|w| w == month),
                    "date in prompt"
                );
            }
            assert!(!actual
                .as_bytes()
                .windows(3)
                .any(|w| w[0].is_ascii_digit() && w[1] == b'/' && w[2].is_ascii_digit()));
        }
    }
}

#[tokio::test]
async fn prompt_plurals_thousands_omissions_and_changed_rates() {
    let zero = CostReport {
        period_label: "the last 24 hours".into(),
        ..Default::default()
    };
    assert!(crate::domain::cost_prompt::cost_prompt(&zero, "Home")
        .unwrap()
        .contains(
            "- 0.0 % of the 0.0 kWh bought from the grid was off-peak; 0.0 % was at peak times"
        ));
    let mut r = golden_report("site-a", false).await;
    r.happy_hours = 2;
    r.saving_sessions = 2;
    r.load = 1234.5;
    r.saving_p = Some(123456.0);
    r.rate_changed = true;
    let prompt = crate::domain::cost_prompt::cost_prompt(&r, "Home").unwrap();
    assert!(prompt.contains("2 free-electricity Octopus Happy Hours booked were"));
    assert!(prompt.contains("2 Octopus Saving Sessions;"));
    assert!(prompt.contains("1,234.5 kWh"));
    assert!(prompt.contains("£1,234.56"));
    assert!(prompt.contains("current prices; prices changed during the period and each half-hour is costed at the price in force"));
    r.saving_sessions = 1;
    assert!(crate::domain::cost_prompt::cost_prompt(&r, "Home")
        .unwrap()
        .contains("1 Octopus Saving Session;"));
    r.happy_hours = 0;
    r.saving_sessions = 0;
    r.solar_value_p = Some(0.0);
    r.battery_value_p = Some(0.0);
    let prompt = crate::domain::cost_prompt::cost_prompt(&r, "Home").unwrap();
    assert!(!prompt.contains("- Of the saving"));
    assert!(!prompt.contains("- The automation also joined"));
}

/// Booked sessions without credited imports should be excluded from the cost narrative.
#[tokio::test]
async fn zero_value_happy_hours_are_not_listed() {
    let mut r = golden_report("site-a", false).await;
    r.happy_hours = 2;
    r.happy_hour_kwh = 0.0;
    r.happy_hour_value_p = Some(0.0);
    let prompt = crate::domain::cost_prompt::cost_prompt(&r, "Home").unwrap();
    assert!(!prompt.contains("free-electricity Octopus Happy Hour"), "{prompt}");
    r.happy_hour_value_p = Some(49.0);
    assert!(!crate::domain::cost_prompt::cost_prompt(&r, "Home").unwrap().contains("free-electricity Octopus Happy Hour"));
    r.happy_hour_value_p = Some(381.0);
    r.happy_hour_kwh = 10.2;
    assert!(crate::domain::cost_prompt::cost_prompt(&r, "Home")
        .unwrap()
        .contains("- Of the saving, 2 free-electricity Octopus Happy Hours booked were worth £3.81 (10.2 kWh imported free)"));
}

#[tokio::test]
async fn rate_change_reprices_at_slot_and_export_agreement() {
    let (from, to) = window();
    let history = FixtureHistory::real();
    let mut slots = counter_slots(&history.counters["site-a"][0], from, to);
    let rates = vec![
        TariffRate {
            direction: "import".into(),
            register: "day".into(),
            tariff_code: "E-1R-TEST-D".into(),
            from_ms: 0,
            to_ms: Some(from + DAY_MS),
            value_inc_vat: 30.0,
        },
        TariffRate {
            direction: "import".into(),
            register: "day".into(),
            tariff_code: "E-1R-TEST-D".into(),
            from_ms: from + DAY_MS,
            to_ms: None,
            value_inc_vat: 40.0,
        },
        TariffRate {
            direction: "import".into(),
            register: "night".into(),
            tariff_code: "E-1R-TEST-D".into(),
            from_ms: 0,
            to_ms: None,
            value_inc_vat: 7.0,
        },
        TariffRate {
            direction: "export".into(),
            register: "standard".into(),
            tariff_code: "E-1R-EXPORT-D".into(),
            from_ms: 0,
            to_ms: None,
            value_inc_vat: 15.0,
        },
    ];
    for s in &mut slots {
        price_slot(
            s,
            &rates,
            &BTreeMap::new(),
            &[],
            &TariffConfig::default(),
            true,
        );
    }
    let r = aggregate(&slots, &rates, None, true, from, to, to).unwrap();
    assert!(r.rate_changed);
    let before = slots
        .iter()
        .find(|s| s.start_ms == from + 12 * 3_600_000)
        .unwrap();
    let after = slots
        .iter()
        .find(|s| s.start_ms == from + DAY_MS + 12 * 3_600_000)
        .unwrap();
    assert_eq!(before.rate_p, Some(30.0));
    assert_eq!(after.rate_p, Some(40.0));
    assert_eq!(
        after.cost_p,
        Some(after.imp_kwh * 40.0 - after.exp_kwh * 15.0)
    );
}

struct LeakingHttp;
#[async_trait]
impl CostHttp for LeakingHttp {
    async fn get(&self, _: &str, _: &[(String, String)], _: bool) -> Result<Value, String> {
        Err("fakeKey fakeAccount fakeMPAN fakeSerial".into())
    }
}

#[tokio::test]
async fn supervisor_starts_ledger_without_waiting_for_storage() {
    use std::sync::RwLock;
    struct Store;
    impl ConfigStore for Store {
        fn save(&self, _: &AppConfig) -> anyhow::Result<()> {
            Ok(())
        }
    }
    let cfg = Arc::new(RwLock::new(AppConfig {
        auth: None,
        tailnet: None,
        cf_access: None,
        server: ServerCfg {
            ws_addr: "127.0.0.1:0".into(),
            poll_ms: 1000, ui_dir: None,
        },
        history: None,
        alerts: None,
        notify: None,
        narrative: None,
        sites: vec![fixture_site("site-c")],
        orphans: vec![],
        models: BTreeMap::new(),
    }));
    let history = Arc::new(FixtureHistory {
        prepare_gate: Some(Arc::new(tokio::sync::Notify::new())),
        ..Default::default()
    });
    let supervisor = crate::app::Supervisor::new(
        cfg.clone(),
        crate::adapters::ws_api::WsApi::new(cfg.clone()),
        Arc::new(Store),
        Some(history),
        crate::domain::NotificationDispatcher::disabled(),
        InstanceMode::production(),
    );
    // Storage cannot finish initialising. reconcile still returns immediately
    // and creates one independently abortable task per configured site.
    supervisor.reconcile();
    assert_eq!(supervisor.running.lock().unwrap().cost.len(), 1);
    tokio::task::yield_now().await;
    let first = supervisor.running.lock().unwrap().cost["site-c"]
        .sig
        .clone();
    supervisor.reconcile();
    assert_eq!(
        supervisor.running.lock().unwrap().cost["site-c"].sig,
        first
    );
    cfg.write().unwrap().sites[0].tariff = Some(TariffConfig {
        offpeak: vec!["00:00-06:00".into()],
    });
    supervisor.reconcile();
    assert_ne!(
        supervisor.running.lock().unwrap().cost["site-c"].sig,
        first
    );
    cfg.write().unwrap().sites.clear();
    supervisor.reconcile();
    assert!(supervisor.running.lock().unwrap().cost.is_empty());
}

struct FailedSource {
    calls: std::sync::atomic::AtomicU64,
    unhealthy: std::sync::atomic::AtomicBool,
}
#[async_trait]
impl FlexEventSource for FailedSource {
    fn integration_health(&self) -> OctopusHealth {
        OctopusHealth {
            last_error: self
                .unhealthy
                .load(std::sync::atomic::Ordering::Relaxed)
                .then(|| "auth".into()),
            ..Default::default()
        }
    }
    async fn events(&self) -> Result<Vec<crate::domain::FlexEvent>, String> {
        Ok(vec![])
    }
    async fn join(&self, _: &str) -> Result<(), FlexMutationError> {
        panic!("read only")
    }
    async fn book(&self, _: &str) -> Result<(), FlexMutationError> {
        panic!("read only")
    }
    async fn cost_inputs(&self, _: i64, _: i64, _: i64) -> Result<CostInputs, String> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Err("fakeKey fakeAccount fakeMPAN fakeSerial".into())
    }
}
#[tokio::test]
async fn refresh_health_poll_floor_backoff_and_no_unconfigured_requests() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let source = Arc::new(FailedSource {
        calls: AtomicU64::new(0),
        unhealthy: AtomicBool::new(true),
    });
    let mut site = fixture_site("site-a");
    site.octopus.as_mut().unwrap().poll_ms = Some(1_800_000);
    let mut job = LedgerJob::new(
        site,
        Arc::new(FixtureHistory::default()),
        Some(source.clone()),
        None,
    );
    let now = 100 * DAY_MS;
    assert!(!job.refresh(now).await.unwrap());
    assert_eq!(source.calls.load(Ordering::Relaxed), 0);
    source.unhealthy.store(false, Ordering::Relaxed);
    assert_eq!(
        job.refresh(now).await.unwrap_err(),
        "Octopus cost refresh unavailable"
    );
    assert_eq!(source.calls.load(Ordering::Relaxed), 1);
    assert!(!job.refresh(now + 1_799_999).await.unwrap());
    assert_eq!(source.calls.load(Ordering::Relaxed), 1);
    assert!(job.refresh(now + 1_800_000).await.is_err());
    assert_eq!(job.next_refresh, now + 5_400_000);
    assert_eq!(job.backoff_ms, 7_200_000);
    let mut plain = LedgerJob::new(
        fixture_site("site-c"),
        Arc::new(FixtureHistory::default()),
        None,
        None,
    );
    assert!(!plain.refresh(now).await.unwrap());
}

/// Records the meter window requested and returns one meter value 60 days old.
struct MeterWindowSource {
    meter_from: std::sync::Mutex<Vec<i64>>,
    old_slot: i64,
}
#[async_trait]
impl FlexEventSource for MeterWindowSource {
    async fn events(&self) -> Result<Vec<crate::domain::FlexEvent>, String> {
        Ok(vec![])
    }
    async fn join(&self, _: &str) -> Result<(), FlexMutationError> {
        panic!("read only")
    }
    async fn book(&self, _: &str) -> Result<(), FlexMutationError> {
        panic!("read only")
    }
    async fn cost_inputs(&self, _: i64, _: i64, meter_from: i64) -> Result<CostInputs, String> {
        self.meter_from.lock().unwrap().push(meter_from);
        let mut inputs = CostInputs::default();
        if meter_from <= self.old_slot {
            inputs.meter.insert(self.old_slot, 1.25);
        }
        Ok(inputs)
    }
}

/// The first refresh covers the full 90-day meter window. Later refreshes keep
/// that history available while fetching the most recent seven days.
#[tokio::test]
async fn first_refresh_loads_ninety_days_of_meter_then_seven() {
    let now = 200 * DAY_MS;
    let source = Arc::new(MeterWindowSource {
        meter_from: Default::default(),
        old_slot: now - 60 * DAY_MS,
    });
    let mut job = LedgerJob::new(
        fixture_site("site-a"),
        Arc::new(FixtureHistory::default()),
        Some(source.clone()),
        None,
    );
    assert!(job.refresh(now).await.unwrap());
    assert_eq!(job.meter.get(&(now - 60 * DAY_MS)), Some(&1.25), "old meter value kept for recompute");
    let later = job.next_refresh;
    assert!(job.refresh(later).await.unwrap());
    let windows = source.meter_from.lock().unwrap().clone();
    assert_eq!(windows, vec![now - 90 * DAY_MS, later - 7 * DAY_MS]);
}

#[tokio::test]
async fn shared_storage_keeps_sites_and_meter_rewrites_isolated() {
    let (from, to) = window();
    let history = Arc::new(FixtureHistory::real());
    for id in ["site-a", "site-b"] {
        let inputs = cost_octopus::fetch_inputs(
            &FixtureHttp::new(id),
            "fakeAccount",
            "fakeMPAN",
            from,
            to + DAY_MS,
            from,
        )
        .await
        .unwrap();
        let mut job = LedgerJob::new(
            fixture_site(id),
            history.clone(),
            Some(Arc::new(FixtureSource { inputs })),
            Some(Arc::new(FixtureState::real(id))),
        );
        job.initialise().await.unwrap();
        job.refresh(to).await.unwrap();
        job.fill(from, to).await.unwrap();
    }
    assert_eq!(history.slots.lock().unwrap().len(), 192);
    for id in ["site-a", "site-b"] {
        let config = fixture_site(id);
        let rates = history.tariff_rates(id).await.unwrap();
        let slots = history.energy_slots(id, from, to).await.unwrap();
        let got = aggregate(&slots, &rates, None, true, from, to, to).unwrap();
        let want = golden_report(&config.id, true).await;
        assert_eq!(got.actual_p, want.actual_p);
        assert_eq!(got.happy_hours, want.happy_hours);
    }
}

#[tokio::test]
async fn ledger_follows_replacement_account_client_without_a_config_change() {
    use std::sync::RwLock;
    struct Store;
    impl ConfigStore for Store {
        fn save(&self, _: &AppConfig) -> anyhow::Result<()> {
            Ok(())
        }
    }
    let dir = std::env::temp_dir().join(format!("cost-key-refresh-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut site = fixture_site("site-a");
    site.octopus.as_mut().unwrap().state_path =
        dir.join("state.json").to_string_lossy().into_owned();
    let cfg = Arc::new(RwLock::new(AppConfig {
        auth: None,
        tailnet: None,
        cf_access: None,
        server: ServerCfg {
            ws_addr: "127.0.0.1:0".into(),
            poll_ms: 1000, ui_dir: None,
        },
        history: None,
        alerts: None,
        notify: None,
        narrative: None,
        sites: vec![site],
        orphans: vec![],
        models: BTreeMap::new(),
    }));
    let history = Arc::new(FixtureHistory {
        prepare_gate: Some(Arc::new(tokio::sync::Notify::new())),
        ..Default::default()
    });
    let mut supervisor = crate::app::Supervisor::new(
        cfg.clone(),
        crate::adapters::ws_api::WsApi::new(cfg),
        Arc::new(Store),
        Some(history),
        crate::domain::NotificationDispatcher::disabled(),
        InstanceMode::production(),
    );
    supervisor.octopus_factory = Some(Arc::new(|_, _| {
        Ok(Arc::new(FixtureSource {
            inputs: CostInputs::default(),
        }))
    }));
    supervisor.reconcile();
    let before = supervisor.running.lock().unwrap().cost["site-a"]
        .sig
        .clone();
    let config = supervisor.snapshot();
    // Refresh stored credentials without editing the site configuration.
    supervisor.refresh_octopus_credentials("site-a");
    let after = supervisor.running.lock().unwrap().cost["site-a"]
        .sig
        .clone();
    assert_ne!(before, after);
    assert_eq!(
        serde_json::to_value(config.sites).unwrap(),
        serde_json::to_value(supervisor.snapshot().sites).unwrap()
    );
    supervisor.reconcile();
    assert_eq!(supervisor.running.lock().unwrap().cost["site-a"].sig, after);
    drop(supervisor);
    std::fs::remove_dir_all(dir).unwrap();
}
#[tokio::test]
async fn no_credentials_in_errors_or_captured_logs() {
    #[derive(Clone, Default)]
    struct Writer(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Writer {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Writer {
        type Writer = Self;
        fn make_writer(&'a self) -> Self {
            self.clone()
        }
    }
    let writer = Writer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let (from, to) = window();
    let error = cost_octopus::fetch_inputs(&LeakingHttp, "fakeAccount", "fakeMPAN", from, to, from)
        .await
        .unwrap_err();
    tracing::warn!(%error,"cost refresh failed");
    let public = format!(
        "{error} {}",
        String::from_utf8(writer.0.lock().unwrap().clone()).unwrap()
    );
    for secret in ["fakeKey", "fakeAccount", "fakeMPAN", "fakeSerial"] {
        assert!(!public.contains(secret));
    }
}

#[tokio::test]
async fn meter2_ledger_fills_and_repairs_historical_solar() {
    let (from, _) = window();
    let to = from + SLOT_MS;
    let mut history = FixtureHistory::real();
    history.meter2.insert(from, 0.641);
    let history = Arc::new(history);
    let mut config = fixture_site("site-a");
    let mut job = LedgerJob::new(config.clone(), history.clone(), None, None);
    job.rates = vec![TariffRate {
        direction: "import".into(),
        register: "standard".into(),
        tariff_code: "test".into(),
        from_ms: from,
        to_ms: None,
        value_inc_vat: 30.0,
    }];
    // Seed a priced strings-mode row, then switch to meter2 without discarding
    // its import source, counters or historical price.
    job.fill(from, to).await.unwrap();
    let original = history
        .energy_slots("site-a", from, to)
        .await
        .unwrap()
        .remove(0);
    let inverter = serde_json::from_value(json!({
        "id":"fox", "name":"Fox", "manufacturer":"FoxESS", "model":"AC1-5.0-E",
        "batteries":[], "source": {"type":"foxess_cloud", "device_sn":"SN1",
        "api_key":"${FOX_KEY}", "pv_source":"meter2"}
    }))
    .unwrap();
    config.inverters.push(inverter);
    job.site = config;
    job.rates.clear(); // Existing prices must survive an unavailable tariff refresh.
    job.fill(from, to).await.unwrap();
    let repaired = history
        .energy_slots("site-a", from, to)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(repaired.pv_kwh, 0.641);
    assert_eq!(repaired.imp_kwh, original.imp_kwh);
    assert_eq!(repaired.imp_source, original.imp_source);
    assert_eq!(repaired.rate_p, Some(30.0));
    assert_eq!(
        repaired.solar_value_p,
        Some((0.641 - repaired.exp_kwh).max(0.0) * 30.0)
    );
    // New rows use power too, with no fallback when raw meter2 is missing.
    history.slots.lock().unwrap().clear();
    job.fill(from, to + SLOT_MS).await.unwrap();
    let rows = history
        .energy_slots("site-a", from, to + SLOT_MS)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].pv_kwh, 0.641);
    let report = aggregate(&rows, &[], None, true, from, to, to).unwrap();
    assert_eq!(report.pv, 0.641);
}
