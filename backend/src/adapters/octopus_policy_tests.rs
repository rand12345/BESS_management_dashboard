// Offline router tests using the real TOML writer and Origin middleware.
struct PolicyConfig {
    config: Mutex<AppConfig>,
    path: std::path::PathBuf,
    shadow: bool,
}

impl ConfigService for PolicyConfig {
    fn octopus_secrets_path(&self) -> Option<std::path::PathBuf> { Some(self.path.with_file_name("site-secrets.toml")) }
    fn is_shadow(&self) -> bool { self.shadow }
    fn snapshot(&self) -> AppConfig { self.config.lock().unwrap().clone() }
    fn commit_sites(&self, sites: Vec<Site>) -> Result<(), String> {
        use crate::ports::ConfigStore;
        let mut cfg = self.config.lock().unwrap();
        cfg.sites = sites;
        crate::adapters::toml_config::TomlConfig { path: self.path.clone() }
            .save(&cfg).map_err(|error| error.to_string())
    }
    fn commit_topology(&self, _: Vec<Site>, _: Vec<Inverter>) -> Result<(), String> { unreachable!() }
    fn commit_models(&self, _: BTreeMap<String, ModelMap>) -> Result<(), String> { unreachable!() }
}

fn policy_router(svc: Svc, ctx: auth::AuthContext) -> Router {
    routes(svc, None, None,
        Arc::new(TestFlexEventReader { result: Ok(vec![]) }),
        Arc::new(TestAxleEventSourceFactory { result: Ok(vec![]) }))
        .layer(Extension(ctx))
        .layer(axum::middleware::from_fn_with_state(
            http_guard::RequestPolicy::new("", ""), http_guard::check_origin))
}

async fn policy_put(app: Router, body: &str, origin: Option<&str>) -> Response {
    let mut request = Request::builder().method(Method::PUT)
        .uri("/api/plants/site-1/octopus/policy").header(header::HOST, "localhost:8081")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(origin) = origin { request = request.header(header::ORIGIN, origin); }
    app.oneshot(request.body(Body::from(body.to_owned())).unwrap()).await.unwrap()
}

#[tokio::test]
async fn octopus_policy_router_roles_origin_schema_shadow_and_persistence() {
    use crate::ports::{ConfigStore, ConfigRepo};
    let fixture = SecurityRouter::new();
    let path = fixture.dir.join("sites.toml");
    let mut cfg = fixture.svc.snapshot();
    for (index, site) in cfg.sites.iter_mut().enumerate() {
        site.octopus = Some(crate::domain::OctopusSiteCfg {
            api_key: "${OCTOPUS_API_POLICY_TEST}".into(),
            account_number: format!("account-{index}"),
            supply_point: "9990000000000".into(),
            ..Default::default()
        });
    }
    let store = crate::adapters::toml_config::TomlConfig { path: path.clone() };
    store.save(&cfg).unwrap();
    let initial_file = std::fs::read(&path).unwrap();
    let before: toml::Value = toml::from_str(std::str::from_utf8(&initial_file).unwrap()).unwrap();
    let admin = auth::AuthContext { identity: Some("policy-admin@example.invalid".into()),
        role: auth::Role::Admin, scope: auth::Scope::All, ingress: auth::Ingress::AdminNetwork, site_order: vec![] };
    let svc: Svc = Arc::new(PolicyConfig { config: Mutex::new(cfg.clone()), path: path.clone(), shadow: false });
    let body = r#"{"auto_join":true,"dry_run":false}"#;
    for role in [auth::Role::SiteOwner, auth::Role::ReadOnly] {
        for scoped in [true, false] {
            let ctx = auth::AuthContext { role, scope: auth::Scope::Sites(vec![if scoped { "site-1" } else { "site-2" }.into()]), ..admin.clone() };
            let response = policy_put(policy_router(svc.clone(), ctx), body, None).await;
            // Decision 2: an in-scope site owner may edit policy (old 403 → 200).
            assert_eq!(response.status(), if !scoped { StatusCode::NOT_FOUND } else if role == auth::Role::SiteOwner { StatusCode::OK } else { StatusCode::FORBIDDEN });
            if scoped && role == auth::Role::SiteOwner { svc.commit_sites(cfg.sites.clone()).unwrap(); }
            assert_eq!(std::fs::read(&path).unwrap(), initial_file);
        }
    }
    assert_eq!(policy_put(policy_router(svc.clone(), auth::decide(auth::Ingress::Other, None)), body, None).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(std::fs::read(&path).unwrap(), initial_file);
    for invalid in [r#"{"auto_join":true,"dry_run":false,"secret":"x"}"#, r#"{"auto_join":true}"#,
        r#"{"dry_run":false}"#, r#"{"auto_join":1,"dry_run":false}"#] {
        assert_eq!(policy_put(policy_router(svc.clone(), admin.clone()), invalid, None).await.status(), StatusCode::BAD_REQUEST);
        assert_eq!(std::fs::read(&path).unwrap(), initial_file);
    }
    assert_eq!(policy_put(policy_router(svc.clone(), admin.clone()), body, Some("https://evil.example.com")).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(std::fs::read(&path).unwrap(), initial_file);
    // Also exercise the production router/auth/guard stack, with a configured network admin.
    assert_eq!(fixture.request(TEST_ADMIN_PEER, Method::PUT, "/api/plants/site-1/octopus/policy",
        Some("localhost:8081"), &[("origin", "https://evil.example.com")], body).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(std::fs::read(&path).unwrap(), initial_file);
    let shadow: Svc = Arc::new(PolicyConfig { config: Mutex::new(cfg.clone()), path: path.clone(), shadow: true });
    assert_eq!(policy_put(policy_router(shadow, admin.clone()), body, None).await.status(), StatusCode::FORBIDDEN);
    let mut no_octopus = cfg.clone(); no_octopus.sites[0].octopus = None;
    let no_octopus: Svc = Arc::new(PolicyConfig { config: Mutex::new(no_octopus), path: path.clone(), shadow: false });
    let response = policy_put(policy_router(no_octopus, admin.clone()), body, None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes(), "Octopus not configured");
    assert_eq!(std::fs::read(&path).unwrap(), initial_file);
    // An actually set reference must remain literal, even though it resolves.
    std::env::set_var("OCTOPUS_API_POLICY_TEST", "POLICY-SECRET-MUST-NEVER-BE-WRITTEN");
    let response = policy_put(policy_router(svc.clone(), admin.clone()), body, Some("http://localhost:5173")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let response: serde_json::Value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(response, serde_json::json!({"auto_join":true,"dry_run":false}));
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("${OCTOPUS_API_POLICY_TEST}"));
    assert!(!written.contains("POLICY-SECRET-MUST-NEVER-BE-WRITTEN"));
    std::env::remove_var("OCTOPUS_API_POLICY_TEST");
    let mut expected = before;
    expected["site"][0]["octopus"]["auto_join"] = toml::Value::Boolean(true);
    expected["site"][0]["octopus"]["dry_run"] = toml::Value::Boolean(false);
    assert_eq!(toml::from_str::<toml::Value>(&written).unwrap(), expected, "every other TOML key at every site must survive");
    let loaded = store.load().unwrap();
    assert_eq!(loaded.sites[0].octopus.as_ref().unwrap().api_key, "${OCTOPUS_API_POLICY_TEST}");
    assert_eq!(serde_json::to_value(loaded.sites).unwrap(), serde_json::to_value(svc.snapshot().sites).unwrap());
    // Missing site and no-Octopus paths agree with the existing read scope rules.
    let response = policy_router(svc, admin).oneshot(Request::builder().method(Method::PUT)
        .uri("/api/plants/missing/octopus/policy").header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body)).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
