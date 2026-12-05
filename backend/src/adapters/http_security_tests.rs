// Included in rest_api::tests to reuse the offline port fixtures. All requests
// traverse WsApi's production router, auth middleware and real route handlers.
use crate::adapters::{admin, http_guard, ws_api::WsApi};
use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Method, Request};
use http_body_util::BodyExt;
use tower::ServiceExt;

const TEST_ADMIN_PEER: &str = "203.0.113.5:1234";

struct SecurityRouter {
    app: Router,
    dir: std::path::PathBuf,
    svc: Svc,
}

impl Drop for SecurityRouter {
    fn drop(&mut self) { std::fs::remove_dir_all(&self.dir).unwrap(); }
}

impl SecurityRouter {
    fn new() -> Self { Self::with_auth(auth::AuthConfig::default()) }

    fn with_auth(mut auth_cfg: auth::AuthConfig) -> Self {
        auth_cfg.auth = Some(crate::ports::AuthSettings {
            mode: crate::ports::AuthMode::Network,
            admin_cidrs: vec!["203.0.113.0/24".into()],
            trust_loopback_proxy: true,
        });
        Self::with_bind(auth_cfg, "127.0.0.1:0")
    }

    fn with_bind(auth_cfg: auth::AuthConfig, bind: &str) -> Self {
        let instance = crate::adapters::ws_api::InstanceStatus {
            demo: false,
            auth_mode: auth_cfg.mode(),
            open_access_warning: auth_cfg.open_access_warning(bind.parse().unwrap()),
        };
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("bess-http-security-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<!doctype html><title>Dashboard test SPA</title>").unwrap();
        let svc = service();
        let mut inv = inverter("inv-1", Some(source()));
        inv.batteries.push(crate::domain::Battery {
            id: "battery-1".into(), name: "Battery".into(), manufacturer: "Test".into(), model: "Test".into(), source: source(),
        });
        let first = site(vec![inv]);
        let mut other = site(vec![inverter("inv-2", Some(source()))]);
        other.id = "site-2".into();
        other.inverters[0].batteries.push(crate::domain::Battery {
            id: "battery-2".into(), name: "Other battery".into(), manufacturer: "Test".into(), model: "Test".into(), source: source(),
        });
        svc.commit_sites(vec![first, other]).unwrap();
        let history: Arc<dyn HistoryStore> = Arc::new(TestHistoryStore {
            series: vec![], stats: BTreeMap::new(), records: vec![], error: None, requested: Mutex::new(vec![]),
        });
        let rest = routes(svc.clone(), Some(history), None,
            Arc::new(TestFlexEventReader { result: Ok(vec![]) }),
            Arc::new(TestAxleEventSourceFactory { result: Ok(vec![]) }));
        let auth = Arc::new(RwLock::new(auth_cfg));
        let admin = admin::AdminApiState { cfg: auth.clone(), users_path: dir.join("users.toml"), access: Some(Arc::new(crate::adapters::access_tracker::AccessTracker::new(Arc::new(crate::adapters::access_tracker::MemoryAccessLog::default())))), policy_sync: None };
        let api = WsApi::new(Arc::new(RwLock::new(svc.snapshot())))
            .with_instance(instance, tokio::sync::watch::channel(false).1);
        let policy = http_guard::RequestPolicy::new("dashboard.example.com", "https://dashboard.example.com,http://192.0.2.5:5173,http://198.51.100.5:5173");
        let app = api.router(rest, auth, admin, Some(dir.clone()), policy);
        Self { app, dir, svc }
    }

    async fn request(&self, peer: &str, method: Method, path: &str, host: Option<&str>, headers: &[(&str, &str)], body: &str) -> Response {
        let mut request = Request::builder().method(method).uri(path).header(header::CONTENT_TYPE, "application/json");
        if let Some(host) = host { request = request.header(header::HOST, host); }
        for (name, value) in headers { request = request.header(*name, *value); }
        self.app.clone().layer(MockConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()))
            .oneshot(request.body(Body::from(body.to_owned())).unwrap()).await.unwrap()
    }

    async fn get(&self, path: &str) -> Response {
        self.request(TEST_ADMIN_PEER, Method::GET, path, Some("192.0.2.5:8081"), &[], "").await
    }
}

#[tokio::test]
async fn foreign_origin_cannot_create_or_modify_users_file() {
    let fixture = SecurityRouter::new();
    let path = fixture.dir.join("users.toml");
    for existing in [false, true] {
        if existing { std::fs::write(&path, "sentinel: must survive rejected PUT").unwrap(); }
        let response = fixture.request(TEST_ADMIN_PEER, Method::PUT, "/api/admin/users", Some("192.0.2.5:8081"),
            &[("origin", "https://evil.example.com")], r#"{"users":[]}"#).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(response.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        if existing { assert_eq!(std::fs::read_to_string(&path).unwrap(), "sentinel: must survive rejected PUT"); }
        else { assert!(!path.exists()); }
    }
}

#[tokio::test]
async fn same_hostname_and_no_origin_reach_admin_handler() {
    let fixture = SecurityRouter::new();
    for origin in [Some("https://192.0.2.5:5173"), None] {
        let headers: Vec<_> = origin.map(|o| ("origin", o)).into_iter().collect();
        let response = fixture.request(TEST_ADMIN_PEER, Method::PUT, "/api/admin/users", Some("192.0.2.5:8081"),
            &headers, r#"{"users":[]}"#).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(std::fs::read_to_string(fixture.dir.join("users.toml")).unwrap().contains("admin_cidr"));
    }
}

#[tokio::test]
async fn foreign_origin_blocks_bodyless_post_and_all_unsafe_methods() {
    let fixture = SecurityRouter::new();
    for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
        let response = fixture.request(TEST_ADMIN_PEER, method, "/api/plants/x/money-breaker/reset", Some("localhost:8081"),
            &[("origin", "https://evil.example.com")], "").await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn null_malformed_and_duplicate_origins_fail_closed() {
    let fixture = SecurityRouter::new();
    for headers in [vec![("origin", "null")], vec![("origin", "not an origin")],
        vec![("origin", "https://192.0.2.5"), ("origin", "https://evil.example.com")]] {
        let response = fixture.request(TEST_ADMIN_PEER, Method::PUT, "/api/admin/users", Some("192.0.2.5:8081"),
            &headers, r#"{"users":[]}"#).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(!fixture.dir.join("users.toml").exists());
    }
}

#[tokio::test]
async fn cors_preflight_uses_shared_origin_policy_without_credentials() {
    let fixture = SecurityRouter::new();
    for (origin, allowed) in [("https://evil.example.com", false), ("http://198.51.100.5:5173", true), ("https://192.0.2.5:9999", true), ("null", false)] {
        let response = fixture.request(TEST_ADMIN_PEER, Method::OPTIONS, "/api/admin/users", Some("192.0.2.5:8081"),
            &[("origin", origin), ("access-control-request-method", "PUT"), ("access-control-request-headers", "content-type")], "").await;
        assert_eq!(response.status(), StatusCode::OK);
        if allowed { assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin); }
        else { assert!(!response.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)); }
        assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_METHODS], "GET,POST,PUT,DELETE");
        assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS], "content-type");
        assert!(!response.headers().contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS));
        assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
    }
}

#[tokio::test]
async fn websocket_origin_guard_runs_before_upgrade() {
    let fixture = SecurityRouter::new();
    for (origin, rejected) in [(Some("https://evil.example.com"), true), (Some("https://192.0.2.5:5173"), false), (None, false)] {
        let mut headers = vec![("upgrade", "WebSocket"), ("connection", "upgrade"), ("sec-websocket-version", "13"),
            ("sec-websocket-key", concat!("dGhlIHNhbX", "BsZSBub25jZQ=="))];
        if let Some(origin) = origin { headers.push(("origin", origin)); }
        let response = fixture.request(TEST_ADMIN_PEER, Method::GET, "/ws", Some("192.0.2.5:8081"), &headers, "").await;
        if rejected { assert_eq!(response.status(), StatusCode::FORBIDDEN); }
        else { assert_ne!(response.status(), StatusCode::FORBIDDEN); }
    }
}

#[tokio::test]
async fn host_guard_covers_api_websocket_and_static_fallback() {
    let fixture = SecurityRouter::new();
    for path in ["/api/models", "/ws", "/", "/client/route"] {
        for host in [Some("evil.example.com"), None] {
            let response = fixture.request(TEST_ADMIN_PEER, Method::GET, path, host, &[], "").await;
            assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST, "{path} {host:?}");
            assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(response.headers()[header::REFERRER_POLICY], "same-origin");
        }
        for host in ["192.0.2.5:8081", "localhost:8081", "dashboard.example.com.:8081", "[::1]:8081"] {
            let response = fixture.request(TEST_ADMIN_PEER, Method::GET, path, Some(host), &[], "").await;
            assert_ne!(response.status(), StatusCode::MISDIRECTED_REQUEST, "{path} {host}");
        }
    }
    let response = fixture.request(TEST_ADMIN_PEER, Method::OPTIONS, "/api/models", Some("evil.example.com"),
        &[("origin", "https://dashboard.example.com"), ("access-control-request-method", "GET")], "").await;
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
    assert!(!response.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
}

#[tokio::test]
async fn history_rejects_injection_empty_fields_and_identifier_bounds() {
    let fixture = SecurityRouter::new();
    for fields in ["a%22b", "a%5Cb", "", "a,,b", ",a", "a,", "a-b", "%C3%A9", "%20a", "a,%20b", &"a".repeat(65)] {
        let response = fixture.get(&format!("/api/history?site=site-1&fields={fields}")).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{fields}");
    }
    for id in ["bad%27site", "bad%5Csite", "", &"a".repeat(65)] {
        for path in [format!("/api/history?site={id}&fields=a"), format!("/api/history?site=site-1&battery={id}&fields=a"),
            format!("/api/alerts?site={id}")] {
            assert_eq!(fixture.get(&path).await.status(), StatusCode::BAD_REQUEST, "{path}");
        }
    }
    for fields in ["a_1,PV", &"a".repeat(64)] {
        assert_eq!(fixture.get(&format!("/api/history?site=site-1&fields={fields}")).await.status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn history_battery_must_belong_to_site_in_current_config() {
    let fixture = SecurityRouter::new();
    for battery in ["missing", "battery-2"] {
        let response = fixture.get(&format!("/api/history?site=site-1&battery={battery}&fields=battery_soc_pct")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    let path = "/api/history?site=site-1&battery=battery-1&fields=battery_soc_pct";
    assert_eq!(fixture.get(path).await.status(), StatusCode::OK);
    fixture.svc.commit_sites(vec![]).unwrap();
    assert_eq!(fixture.get(path).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn report_and_energy_path_ids_are_validated_before_queries() {
    let fixture = SecurityRouter::new();
    for id in ["bad%27site", "bad%5Csite", &"a".repeat(65)] {
        for suffix in ["report", "energy/today"] {
            assert_eq!(fixture.get(&format!("/api/plants/{id}/{suffix}")).await.status(), StatusCode::BAD_REQUEST);
        }
    }
}

#[tokio::test]
async fn models_and_alert_channels_require_privileged_role() {
    let fixture = SecurityRouter::new();
    for (path, denied) in [("/api/models", StatusCode::FORBIDDEN), ("/api/plants/site-1/alert-rules", StatusCode::FORBIDDEN)] {
        let response = fixture.request("192.0.2.20:1234", Method::GET, path, Some("localhost:8081"), &[], "").await;
        assert_eq!(response.status(), denied);
        assert_eq!(fixture.get(path).await.status(), StatusCode::OK);
    }
    // Scope semantics remain those of require_write, including hidden sites.
    for (role, scope, expected) in [(auth::Role::ReadOnly, "site-1", StatusCode::FORBIDDEN),
        (auth::Role::SiteOwner, "site-2", StatusCode::NOT_FOUND)] {
        let ctx = auth::decide(auth::Ingress::Loopback, Some(("test@example.invalid".into(), role, auth::Scope::Sites(vec![scope.into()]))));
        assert_eq!(get_alert_rules(Extension(ctx), Path("site-1".into()), State(fixture.svc.clone())).await.err(), Some(expected));
    }
    let ctx = auth::decide(auth::Ingress::Loopback, Some(("test@example.invalid".into(), auth::Role::SiteOwner, auth::Scope::Sites(vec!["site-1".into()]))));
    assert!(get_alert_rules(Extension(ctx), Path("site-1".into()), State(fixture.svc.clone())).await.is_ok());
}

#[tokio::test]
async fn headers_cover_api_errors_and_spa_without_csp_on_admin() {
    let fixture = SecurityRouter::new();
    for path in ["/api/models", "/api/history?site=bad%27site&fields=a", "/admin", "/admin/unknown", "/", "/index.html", "/client/route", "/api/unknown"] {
        let response = fixture.get(path).await;
        assert_eq!(response.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(response.headers()[header::REFERRER_POLICY], "same-origin");
        if ["/admin", "/admin/unknown", "/", "/index.html", "/client/route"].contains(&path) {
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_SECURITY_POLICY], http_guard::SPA_CSP);
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert!(std::str::from_utf8(&body).unwrap().contains("Dashboard test SPA"));
        } else { assert!(!response.headers().contains_key(header::CONTENT_SECURITY_POLICY)); }
    }
}

#[tokio::test]
async fn static_cache_headers_manifest_type_and_csp() {
    let fixture = SecurityRouter::new();
    std::fs::create_dir(fixture.dir.join("assets")).unwrap();
    std::fs::create_dir(fixture.dir.join("icons")).unwrap();
    for (path, body) in [("sw.js", "// worker"), ("registerSW.js", "// register"),
        ("manifest.webmanifest", "{}"), ("assets/app-hash.js", "// app"),
        ("assets/app-hash.css", "/* css */"), ("assets/font-hash.woff2", "font"),
        ("icons/icon.svg", "<svg/>"), ("icons/icon-192.png", "png")] {
        std::fs::write(fixture.dir.join(path), body).unwrap();
    }
    let expected_csp = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self' data:; img-src 'self' data:; connect-src 'self' ws: wss:; frame-ancestors 'none'; base-uri 'self'; form-action 'self'; object-src 'none'; manifest-src 'self'; worker-src 'self'";
    assert_eq!(http_guard::SPA_CSP, expected_csp);
    for (path, cache) in [
        ("/", "no-cache"), ("/index.html", "no-cache"), ("/reauth?return=%2F", "no-cache"),
        ("/unknown/route", "no-cache"), ("/admin", "no-cache"), ("/admin/unknown", "no-cache"), ("/sw.js", "no-cache"), ("/registerSW.js", "no-cache"),
        ("/manifest.webmanifest", "no-cache"),
        ("/assets/app-hash.js", "public, max-age=31536000, immutable"),
        ("/assets/app-hash.css", "public, max-age=31536000, immutable"),
        ("/assets/font-hash.woff2", "public, max-age=31536000, immutable"),
        ("/icons/icon.svg", "public, max-age=86400"), ("/icons/icon-192.png", "public, max-age=86400"),
        ("/assets/missing.js", "no-cache"), ("/icons/missing.png", "no-cache"),
    ] {
        let response = fixture.get(path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], cache, "{path}");
        assert_eq!(response.headers()[header::CONTENT_SECURITY_POLICY], expected_csp, "{path}");
        if path == "/manifest.webmanifest" {
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/manifest+json");
        }
    }
    for path in ["/api/me", "/api/models", "/api/unknown", "/api/history?site=bad%27site&fields=a"] {
        let response = fixture.get(path).await;
        assert!(!response.headers().contains_key(header::CACHE_CONTROL), "{path}");
        assert!(!response.headers().contains_key(header::CONTENT_SECURITY_POLICY), "{path}");
    }
}

#[tokio::test]
async fn retired_admin_is_spa_and_users_api_remains_admin_only() {
    let fixture = SecurityRouter::new();
    for peer in [TEST_ADMIN_PEER, "192.0.2.10:1234", "127.0.0.1:1234"] {
        for path in ["/admin", "/admin/unknown"] {
            let response = fixture.request(peer, Method::GET, path, Some("192.0.2.5:8081"), &[], "").await;
            assert_eq!(response.status(), StatusCode::OK, "{peer} {path}");
            assert_eq!(response.headers()[header::CONTENT_SECURITY_POLICY], http_guard::SPA_CSP);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
            assert!(response.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert!(std::str::from_utf8(&body).unwrap().contains("Dashboard test SPA"));
        }
        let response = fixture.request(peer, Method::GET, "/api/admin/users", Some("192.0.2.5:8081"), &[], "").await;
        assert_eq!(response.status(), if peer == TEST_ADMIN_PEER { StatusCode::OK } else { StatusCode::NOT_FOUND });
    }
}

#[tokio::test]
async fn sign_ins_admin_only() {
    let fixture = SecurityRouter::new();
    assert_eq!(fixture.get("/api/admin/sign-ins").await.status(), StatusCode::OK);
    for peer in ["192.0.2.50:1234", "127.0.0.1:1234"] {
        let response = fixture.request(peer, Method::GET, "/api/admin/sign-ins", Some("192.0.2.5:8081"), &[], "").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
#[tokio::test]
async fn cf_site_owner_cannot_read_sign_ins() {
    let mut cfg = auth::AuthConfig::default();
    cfg.users.push(auth::UserCfg { email: "owner@example.com".into(), role: auth::Role::SiteOwner, sites: vec!["site-1".into()] });
    cfg.cf_access = Some(crate::ports::CfAccessCfg { team_domain: "team.cloudflareaccess.com".into(), aud: "test".into(), account_id: None, app_id: None, trust_unverified_headers: true });
    let fixture = SecurityRouter::with_auth(cfg);
    let headers = [("Cf-Access-Authenticated-User-Email", "owner@example.com")];
    let me = fixture.request("127.0.0.1:1234", Method::GET, "/api/me", Some("192.0.2.5:8081"), &headers, "").await;
    let me: serde_json::Value = serde_json::from_slice(&me.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(me["role"], "site_owner");
    let response = fixture.request("127.0.0.1:1234", Method::GET, "/api/admin/sign-ins", Some("192.0.2.5:8081"), &headers, "").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}


#[tokio::test]
async fn open_mode_grants_admin_to_loopback_and_remote_peers() {
    let fixture = SecurityRouter::with_bind(auth::AuthConfig::default(), "0.0.0.0:8080");
    for peer in ["127.0.0.1:2000", "198.51.100.5:2000", TEST_ADMIN_PEER] {
        let me = fixture.request(peer, Method::GET, "/api/me", Some("localhost"), &[], "").await;
        let me: serde_json::Value = serde_json::from_slice(&me.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(me["role"], "admin");
        assert_eq!(me["sites"], serde_json::json!(["*"]));
        assert_eq!(fixture.request(peer, Method::GET, "/api/admin/users", Some("localhost"), &[], "").await.status(), StatusCode::OK);
    }
    let response = fixture.get("/api/instance").await;
    let status: serde_json::Value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(status["auth_mode"], "open");
    assert_eq!(status["open_access_warning"], true);
}

#[tokio::test]
async fn loopback_identity_requires_explicit_proxy_trust() {
    let cfg = auth::AuthConfig {
        auth: Some(crate::ports::AuthSettings {
            mode: crate::ports::AuthMode::Network,
            ..Default::default()
        }),
        cf_access: Some(crate::ports::CfAccessCfg {
            team_domain: "team.cloudflareaccess.com".into(), aud: "test".into(),
            account_id: None, app_id: None, trust_unverified_headers: true,
        }),
        users: vec![auth::UserCfg {
            email: "owner@example.com".into(), role: auth::Role::SiteOwner, sites: vec!["site-1".into()],
        }],
        ..Default::default()
    };
    let fixture = SecurityRouter::with_bind(cfg, "127.0.0.1:8080");
    let response = fixture.request(
        "127.0.0.1:2000", Method::GET, "/api/me", Some("localhost"),
        &[("Cf-Access-Authenticated-User-Email", "owner@example.com")], "",
    ).await;
    let me: serde_json::Value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(me["role"], "read_only");
    assert!(me["email"].is_null());
}
