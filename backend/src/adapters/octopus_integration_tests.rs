// Offline integration tests through the router, config writer and Octopus adapter.
fn integration_auth(role: auth::Role, scoped: bool) -> auth::AuthContext {
    auth::AuthContext {
        identity: Some("integration@example.invalid".into()),
        role,
        scope: auth::Scope::Sites(vec![if scoped { "site-1" } else { "site-2" }.into()]),
        ingress: auth::Ingress::Loopback,
        site_order: vec![],
    }
}
fn integration_runtime(
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
    valid: bool,
) -> Arc<IntegrationRuntime> {
    let mut runtime = IntegrationRuntime::default();
    runtime.factory = Arc::new(move |cfg, key| {
        Ok(Arc::new(crate::adapters::octopus::OctopusClient::offline_with_key(
        cfg, key, vec![Ok(r#"{"data":{"obtainKrakenToken":{"token":"test-integration-token","payload":{}}}}"#.into()),
            Ok(serde_json::json!({"data":{"account":{"number":if valid { resolve_secret(&cfg.account_number) } else { "A-00000013".into() }}}}).to_string())], requests.clone())))
    });
    Arc::new(runtime)
}
fn integration_router(
    svc: Svc,
    ctx: auth::AuthContext,
    runtime: Arc<IntegrationRuntime>,
) -> Router {
    routes_with_integration(
        svc,
        None,
        None,
        Arc::new(TestFlexEventReader { result: Ok(vec![]) }),
        Arc::new(TestAxleEventSourceFactory { result: Ok(vec![]) }),
        runtime,
    )
    .layer(Extension(ctx))
    .layer(axum::middleware::from_fn_with_state(
        http_guard::RequestPolicy::new("", ""),
        http_guard::check_origin,
    ))
}
async fn integration_request(
    app: Router,
    method: &str,
    suffix: &str,
    body: serde_json::Value,
    foreign: bool,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/plants/site-1/octopus{suffix}"))
        .header(header::HOST, "localhost:8081")
        .header(header::CONTENT_TYPE, "application/json");
    if foreign {
        request = request.header(header::ORIGIN, "https://foreign.invalid");
    }
    let response = app
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    (
        response.status(),
        String::from_utf8(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap(),
    )
}
fn integration_service(path: std::path::PathBuf, configured: bool, shadow: bool) -> Svc {
    let base = service();
    let mut cfg = base.snapshot();
    let mut first = site(vec![]);
    first.octopus = configured.then(|| crate::domain::OctopusSiteCfg {
        api_key: "${INTEGRATION_TEST_ENV_KEY}".into(),
        account_number: "A-00000011".into(),
        supply_point: "1234567890123".into(),
        ..Default::default()
    });
    let mut second = first.clone();
    second.id = "site-2".into();
    cfg.sites = vec![first, second];
    let svc: Svc = Arc::new(PolicyConfig {
        config: Mutex::new(cfg.clone()),
        path,
        shadow,
    });
    svc.commit_sites(cfg.sites).unwrap();
    svc
}

#[tokio::test]
async fn roles_origin_shadow_schema_and_attempt_limits() {
    let fixture = SecurityRouter::new();
    let path = fixture.dir.join("sites.toml");
    let svc = integration_service(path.clone(), true, false);
    let initial = std::fs::read(&path).unwrap();
    let requests = Arc::new(Mutex::new(vec![]));
    let runtime = integration_runtime(requests.clone(), true);
    let key = concat!("sk_live_", "FAKE000000000003");
    for (ctx, status) in [
        (
            integration_auth(auth::Role::ReadOnly, true),
            StatusCode::FORBIDDEN,
        ),
        (
            integration_auth(auth::Role::SiteOwner, false),
            StatusCode::NOT_FOUND,
        ),
        (
            auth::decide(auth::Ingress::Other, None),
            StatusCode::FORBIDDEN,
        ),
    ] {
        for (method, suffix, body) in [
            ("PUT", "/api-key", serde_json::json!({"api_key":key})),
            ("DELETE", "/api-key", serde_json::json!({})),
            ("PUT", "/settings", serde_json::json!({"poll_ms":1800000})),
            (
                "POST",
                "",
                serde_json::json!({"api_key":key,"account_number":"A-00000011","supply_point":"1234567890123"}),
            ),
            ("DELETE", "", serde_json::json!({})),
        ] {
            assert_eq!(
                integration_request(
                    integration_router(svc.clone(), ctx.clone(), runtime.clone()),
                    method,
                    suffix,
                    body,
                    false
                )
                .await
                .0,
                status
            );
            assert_eq!(std::fs::read(&path).unwrap(), initial);
            assert!(!fixture.dir.join("site-secrets.toml").exists());
        }
    }
    let ctx = integration_auth(auth::Role::SiteOwner, true);
    for (method, suffix, body) in [
        ("PUT", "/api-key", serde_json::json!({"api_key":key})),
        ("DELETE", "/api-key", serde_json::json!({})),
        ("PUT", "/settings", serde_json::json!({"poll_ms":1800000})),
        ("DELETE", "", serde_json::json!({})),
        (
            "POST",
            "",
            serde_json::json!({"api_key":key,"account_number":"A-00000011","supply_point":"1234567890123"}),
        ),
    ] {
        assert_eq!(
            integration_request(
                integration_router(svc.clone(), ctx.clone(), runtime.clone()),
                method,
                suffix,
                body,
                true
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(std::fs::read(&path).unwrap(), initial);
    }
    let shadow = integration_service(fixture.dir.join("shadow.toml"), true, true);
    for (method, suffix, body) in [
        ("PUT", "/api-key", serde_json::json!({"api_key":key})),
        ("DELETE", "/api-key", serde_json::json!({})),
        ("PUT", "/settings", serde_json::json!({"poll_ms":1800000})),
        ("DELETE", "", serde_json::json!({})),
        (
            "POST",
            "",
            serde_json::json!({"api_key":key,"account_number":"A-00000011","supply_point":"1234567890123"}),
        ),
    ] {
        assert_eq!(
            integration_request(
                integration_router(shadow.clone(), ctx.clone(), runtime.clone()),
                method,
                suffix,
                body,
                false
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    assert!(
        requests.lock().unwrap().is_empty(),
        "denied calls never validate"
    );
    for body in [
        serde_json::json!({"api_key":key,"extra":1}),
        serde_json::json!({"api_key":"garbage"}),
        serde_json::json!({"api_key":"sk_live_"}),
        serde_json::json!({"api_key":"sk_test_abc;invalid"}),
        serde_json::json!({"api_key":"sk_live_ééééééééééé"}),
    ] {
        let result = integration_request(
            integration_router(svc.clone(), ctx.clone(), runtime.clone()),
            "PUT",
            "/api-key",
            body,
            false,
        )
        .await;
        assert_eq!(result.0, StatusCode::BAD_REQUEST);
        assert!(!result.1.contains(key));
    }
    assert!(requests.lock().unwrap().is_empty());
    let rejected = integration_runtime(requests.clone(), false);
    for _ in 0..5 {
        let result = integration_request(
            integration_router(svc.clone(), ctx.clone(), rejected.clone()),
            "PUT",
            "/api-key",
            serde_json::json!({"api_key":key}),
            false,
        )
        .await;
        assert_eq!(result.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!result.1.contains(key));
        assert!(!fixture.dir.join("site-secrets.toml").exists());
    }
    assert_eq!(
        integration_request(
            integration_router(svc.clone(), ctx.clone(), rejected.clone()),
            "PUT",
            "/api-key",
            serde_json::json!({"api_key":key}),
            false
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        requests.lock().unwrap().len(),
        10,
        "five token/account pairs only"
    );
    // The bucket is site-specific and expired attempts stop counting.
    assert_eq!(
        integration_request(
            integration_router(
                svc.clone(),
                integration_auth(auth::Role::Admin, true),
                runtime.clone()
            ),
            "PUT",
            "/api-key",
            serde_json::json!({"api_key":format!("  {key}  ")}),
            false
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        crate::adapters::site_secrets::stored_key(
            Some(&fixture.dir.join("site-secrets.toml")),
            "site-1"
        )
        .as_deref(),
        Some(key)
    );
    assert_eq!(std::fs::read(&path).unwrap(), initial);
}

#[tokio::test]
async fn integration_shape_masking_env_store_and_unconfigured() {
    let fixture = SecurityRouter::new();
    let svc = integration_service(fixture.dir.join("sites.toml"), true, false);
    std::env::set_var("INTEGRATION_TEST_ENV_KEY", concat!("sk_live_", "FAKE000000000004"));
    let runtime = integration_runtime(Arc::default(), true);
    for role in [
        auth::Role::Admin,
        auth::Role::SiteOwner,
        auth::Role::ReadOnly,
    ] {
        let (status, body) = integration_request(
            integration_router(svc.clone(), integration_auth(role, true), runtime.clone()),
            "GET",
            "/integration",
            serde_json::json!({}),
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["configured"], true);
        assert_eq!(json["api_key"], "environment");
        assert_eq!(json["can_edit"], role != auth::Role::ReadOnly);
        assert_eq!(
            json["account_number"],
            if role == auth::Role::ReadOnly {
                "••••0011"
            } else {
                "A-00000011"
            }
        );
        assert_eq!(
            json["supply_point"],
            if role == auth::Role::ReadOnly {
                "••••0123"
            } else {
                "1234567890123"
            }
        );
        assert_eq!(json["poll_ms_effective"], 900000);
        assert_eq!(json["health"]["consecutive_failures"], 0);
        for field in [
            "last_ok_ms",
            "last_error_ms",
            "last_error",
            "last_poll_ms",
            "next_poll_ms",
        ] {
            assert!(json["health"].get(field).is_some());
        }
        assert!(json.get("credits").is_some());
        assert!(!body.contains(concat!("sk_live_", "FAKE000000000004")));
    }
    assert_eq!(
        integration_request(
            integration_router(
                svc.clone(),
                integration_auth(auth::Role::SiteOwner, false),
                runtime.clone()
            ),
            "GET",
            "/integration",
            serde_json::json!({}),
            false
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let mut cfg = svc.snapshot();
    cfg.sites[0].octopus.as_mut().unwrap().account_number = "${INTEGRATION_TEST_ACCOUNT}".into();
    std::env::set_var("INTEGRATION_TEST_ACCOUNT", "A-00000011");
    svc.commit_sites(cfg.sites).unwrap();
    let body = integration_request(
        integration_router(
            svc.clone(),
            integration_auth(auth::Role::SiteOwner, true),
            runtime.clone(),
        ),
        "GET",
        "/integration",
        serde_json::json!({}),
        false,
    )
    .await
    .1;
    assert!(body.contains("from server environment"));
    assert!(!body.contains("INTEGRATION_TEST_ACCOUNT"));
    let secrets = fixture.dir.join("site-secrets.toml");
    std::fs::write(&secrets, "invalid TOML secret must never be echoed = [").unwrap();
    let body = integration_request(
        integration_router(
            svc.clone(),
            integration_auth(auth::Role::Admin, true),
            runtime.clone(),
        ),
        "GET",
        "/integration",
        serde_json::json!({}),
        false,
    )
    .await
    .1;
    assert!(body.contains("environment"));
    assert!(!body.contains("invalid TOML"));
    std::fs::remove_file(&secrets).unwrap();
    std::env::remove_var("INTEGRATION_TEST_ENV_KEY");
    std::env::remove_var("INTEGRATION_TEST_ACCOUNT");
    let body = integration_request(
        integration_router(
            svc.clone(),
            integration_auth(auth::Role::Admin, true),
            runtime.clone(),
        ),
        "GET",
        "/integration",
        serde_json::json!({}),
        false,
    )
    .await
    .1;
    assert!(body.contains("missing"));
    let mut cfg = svc.snapshot();
    cfg.sites[0].octopus = None;
    svc.commit_sites(cfg.sites).unwrap();
    let body = integration_request(
        integration_router(svc, integration_auth(auth::Role::ReadOnly, true), runtime),
        "GET",
        "/integration",
        serde_json::json!({}),
        false,
    )
    .await
    .1;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["configured"], false);
    assert_eq!(json["can_edit"], false);
}

#[tokio::test]
async fn round_trip_settings_setup_disconnect_only_change_intended_fields() {
    use crate::ports::ConfigRepo;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let fixture = SecurityRouter::new();
    let path = fixture.dir.join("sites.toml");
    let svc = integration_service(path.clone(), true, false);
    let mut cfg = svc.snapshot();
    cfg.sites[0].octopus.as_mut().unwrap().account_number = "${INTEGRATION_TEST_UNCHANGED_ACCOUNT}".into();
    cfg.sites[1].octopus.as_mut().unwrap().supply_point = "${INTEGRATION_TEST_UNCHANGED_MPAN}".into();
    svc.commit_sites(cfg.sites).unwrap();
    let before: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let runtime = integration_runtime(Arc::default(), true);
    let ctx = integration_auth(auth::Role::SiteOwner, true);
    let app = integration_router(svc.clone(), ctx.clone(), runtime.clone());
    for body in [
        serde_json::json!({"poll_ms":899999}),
        serde_json::json!({"poll_ms":86400001}),
        serde_json::json!({"poll_ms":-1}),
        serde_json::json!({"account_number":"A-0000000a"}),
        serde_json::json!({"account_number":"A-1234567Z"}),
        serde_json::json!({"supply_point":"1234"}),
        serde_json::json!({"auto_join":true}),
    ] {
        assert_eq!(
            integration_request(app.clone(), "PUT", "/settings", body, false)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let patch = serde_json::json!({"include_dev_events":true,"poll_ms":1800000,"supply_point":"9876543210123"});
    assert_eq!(
        integration_request(app.clone(), "PUT", "/settings", patch, false)
            .await
            .0,
        StatusCode::OK
    );
    let mut expected = before.clone();
    expected["site"][0]["octopus"]["include_dev_events"] = toml::Value::Boolean(true);
    expected["site"][0]["octopus"]
        .as_table_mut()
        .unwrap()
        .insert("poll_ms".into(), toml::Value::Integer(1800000));
    expected["site"][0]["octopus"]["supply_point"] = toml::Value::String("9876543210123".into());
    assert_eq!(
        toml::from_str::<toml::Value>(&std::fs::read_to_string(&path).unwrap()).unwrap(),
        expected
    );
    assert_eq!(
        integration_request(
            app.clone(),
            "PUT",
            "/settings",
            serde_json::json!({"account_number":"A-00000011"}),
            false
        )
        .await
        .0,
        StatusCode::OK
    );
    let key = concat!("sk_test_", "FAKE000000000005");
    assert_eq!(
        integration_request(
            app.clone(),
            "PUT",
            "/api-key",
            serde_json::json!({"api_key":key}),
            false
        )
        .await
        .0,
        StatusCode::OK
    );
    let secrets = fixture.dir.join("site-secrets.toml");
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&secrets).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let json: serde_json::Value = serde_json::from_str(
        &integration_request(
            app.clone(),
            "GET",
            "/integration",
            serde_json::json!({}),
            false,
        )
        .await
        .1,
    )
    .unwrap();
    assert_eq!(json["api_key"], "store");
    assert_eq!(
        integration_request(
            app.clone(),
            "DELETE",
            "/api-key",
            serde_json::json!({}),
            false
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(crate::adapters::site_secrets::stored_key(Some(&secrets), "site-1").is_none());
    let before_disconnect = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        integration_request(app.clone(), "DELETE", "", serde_json::json!({}), false)
            .await
            .0,
        StatusCode::OK
    );
    let mut expected: toml::Value = toml::from_str(&before_disconnect).unwrap();
    expected["site"][0]
        .as_table_mut()
        .unwrap()
        .remove("octopus");
    assert_eq!(
        toml::from_str::<toml::Value>(&std::fs::read_to_string(&path).unwrap()).unwrap(),
        expected
    );
    let (status,body)=integration_request(app.clone(),"POST","",serde_json::json!({"api_key":key,"account_number":"A-00000012","supply_point":"1234567890123"}),false).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains(key));
    assert!(body.contains("\"restart_required\":false"));
    let loaded = crate::adapters::toml_config::TomlConfig { path: path.clone() }
        .load()
        .unwrap();
    let p = loaded.sites[0].octopus.as_ref().unwrap();
    assert_eq!(p.api_key, "");
    assert!(p.dry_run);
    assert!(!p.auto_join);
    assert!(!p.include_dev_events);
    assert_eq!(p.poll_ms, None);
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains(key));
    assert!(written.contains("${INTEGRATION_TEST_UNCHANGED_MPAN}"));
    let mut actual: toml::Value = toml::from_str(&written).unwrap();
    actual["site"][0].as_table_mut().unwrap().remove("octopus");
    assert_eq!(actual, expected);
    assert_eq!(integration_request(app.clone(),"POST","",serde_json::json!({"api_key":key,"account_number":"A-00000012","supply_point":"1234567890123"}),false).await.0,StatusCode::CONFLICT);
    assert_eq!(
        integration_request(app, "DELETE", "", serde_json::json!({}), false)
            .await
            .0,
        StatusCode::OK
    );
    assert!(crate::adapters::site_secrets::stored_key(Some(&secrets), "site-1").is_none());
}
