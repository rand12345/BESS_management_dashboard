// Included in rest_api::tests; uses production route handlers and read guards.
#[tokio::test]
async fn report_router_roles_cost_csv_and_unpriced_fallback() {
    use crate::app::cost_ledger::tests::{fixture_site, window, FixtureHistory};
    use crate::domain::cost::*;
    struct Capture(Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl Narrator for Capture {
        async fn narrate(&self, prompt: &str) -> Result<String, String> {
            self.0.lock().unwrap().push(prompt.into());
            Ok("Fixture narrative".into())
        }
    }
    let (from, to) = window();
    let history = Arc::new(FixtureHistory::real());
    let id = "site-c";
    let mut slots = counter_slots(&history.counters[id][0], from, to);
    for s in &mut slots {
        price_slot(
            s,
            &[],
            &BTreeMap::new(),
            &[],
            &TariffConfig::default(),
            false,
        );
    }
    history.write_energy_slots(id, &slots).await.unwrap();
    let svc = service();
    svc.commit_sites(vec![fixture_site(id)]).unwrap();
    let narrator = Arc::new(Capture(Mutex::default()));
    for role in [
        auth::Role::Admin,
        auth::Role::SiteOwner,
        auth::Role::ReadOnly,
    ] {
        for scope in [
            auth::Scope::All,
            auth::Scope::Sites(vec![id.into()]),
            auth::Scope::Sites(vec!["other".into()]),
        ] {
            let ctx = auth::decide(
                auth::Ingress::Loopback,
                Some(("fixture@example.invalid".into(), role, scope)),
            );
            let allowed = ctx.can_read_site(id);
            let app = routes(
                svc.clone(),
                Some(history.clone()),
                Some(narrator.clone()),
                Arc::new(TestFlexEventReader { result: Ok(vec![]) }),
                Arc::new(TestAxleEventSourceFactory { result: Ok(vec![]) }),
            )
            .layer(Extension(ctx));
            for format in ["json", "csv"] {
                let response=app.clone().oneshot(Request::builder().uri(format!("/api/plants/{id}/report?from_ms={from}&to_ms={to}&narrative=true&format={format}")).body(Body::empty()).unwrap()).await.unwrap();
                assert_eq!(
                    response.status(),
                    if allowed {
                        StatusCode::OK
                    } else {
                        StatusCode::NOT_FOUND
                    }
                );
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                if allowed && format == "json" {
                    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(v["cost"]["slots"], 96);
                    assert_eq!(v["cost"]["connected"], false);
                    assert!(v["cost"].get("actual_p").is_none());
                }
                if allowed && format == "csv" {
                    let csv = String::from_utf8(body.to_vec()).unwrap();
                    assert!(csv.starts_with("plant,from_ms,to_ms,section,field,classification,delta,min,max,mean,last,count"));
                    assert!(csv.contains("\n\nCost performance,value\n"));
                    assert!(csv.contains("battery_peak_share,"));
                }
            }
        }
    }
    assert!(narrator
        .0
        .lock()
        .unwrap()
        .iter()
        .all(|p| p.contains("cost performance for its owner") && !p.contains("2026")));
    history.slots.lock().unwrap().clear();
    narrator.0.lock().unwrap().clear();
    let app = routes(
        svc.clone(),
        Some(history),
        Some(narrator.clone()),
        Arc::new(TestFlexEventReader { result: Ok(vec![]) }),
        Arc::new(TestAxleEventSourceFactory { result: Ok(vec![]) }),
    )
    .layer(Extension(auth::decide(auth::Ingress::AdminNetwork, None)));
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/plants/{id}/report?from_ms={from}&to_ms={to}&narrative=true"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(value.get("cost").is_none());
    let report = build_report(&FixtureHistory::default(), id, from, to)
        .await
        .unwrap();
    let prompts = narrator.0.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].starts_with("You write a short factual summary"));
    assert_eq!(prompts[0], report_prompt(&report, &svc));
}

#[tokio::test]
async fn octopus_report_cost_json_and_csv_use_meter_figures() {
    use crate::app::cost_ledger::tests::{
        fixture, fixture_site, window, FixtureHistory, FixtureHttp,
    };
    use crate::domain::cost::*;
    let (from, to) = window();
    let history = Arc::new(FixtureHistory::real());
    let inputs = crate::adapters::cost_octopus::fetch_inputs(
        &FixtureHttp::new("site-b"),
        "fakeAccount",
        "fakeMPAN",
        from,
        to + DAY_MS,
        from,
    )
    .await
    .unwrap();
    let id = "site-b";
    let mut slots = counter_slots(&history.counters[id][0], from, to);
    for s in &mut slots {
        price_slot(
            s,
            &inputs.rates,
            &inputs.meter,
            &[],
            &TariffConfig::default(),
            true,
        );
    }
    history.write_energy_slots(id, &slots).await.unwrap();
    history.write_tariff_rates(id, &inputs.rates).await.unwrap();
    let svc = service();
    svc.commit_sites(vec![fixture_site(id)]).unwrap();
    for role in [
        auth::Role::Admin,
        auth::Role::SiteOwner,
        auth::Role::ReadOnly,
    ] {
        let ctx = auth::decide(
            auth::Ingress::Loopback,
            Some((
                "fixture@example.invalid".into(),
                role,
                auth::Scope::Sites(vec![id.into()]),
            )),
        );
        let app = routes(
            svc.clone(),
            Some(history.clone()),
            None,
            Arc::new(TestFlexEventReader { result: Ok(vec![]) }),
            Arc::new(TestAxleEventSourceFactory { result: Ok(vec![]) }),
        )
        .layer(Extension(ctx));
        for format in ["json", "csv"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!(
                            "/api/plants/{id}/report?from_ms={from}&to_ms={to}&format={format}"
                        ))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            if format == "json" {
                let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let expected = fixture("expected.json")["meter_import"][id]["actual_p"]
                    .as_f64()
                    .unwrap();
                assert!((v["cost"]["actual_p"].as_f64().unwrap() - expected).abs() < 0.01);
                assert_eq!(v["cost"]["coverage"]["meter"], 96);
            } else {
                let text = String::from_utf8(body.to_vec()).unwrap();
                assert!(text.contains("\nCost performance,value\n"));
                assert!(text.contains("actual_p,904.938"));
            }
        }
    }
}
