//! WebSocket API (axum) — implements the `WsPublisher` port. On connect each
//! client gets a `hello` (topology) then a live stream of `snapshot`s fanned
//! out via a broadcast channel.
use crate::adapters::{admin, auth, cf_access, http_guard, rest_api};
use crate::adapters::access_tracker::{AccessTracker, now_ms, sanitise};
use crate::ports::{SeenRecord, SignInRecord};
use crate::domain::{ServerMsg, Snapshot, WireSite};
use crate::ports::{
    AppConfig, AxleEventSourceFactory, ConfigService, FlexEventReader,
    HistoryStore, Narrator, WsPublisher,
};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::{from_fn, from_fn_with_state, Next};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use tokio::sync::{broadcast, watch};
use tower_http::services::{ServeDir, ServeFile};

#[derive(Clone)]
pub struct WsApi {
    tx: broadcast::Sender<String>,
    last_snapshots: Arc<RwLock<BTreeMap<String, Snapshot>>>,
    /// Shared live config — `hello` reads the current sites on each connect, so
    /// topology edits are reflected without a restart.
    cfg: Arc<RwLock<AppConfig>>,
    access: Option<Arc<AccessTracker>>,
    instance: InstanceStatus,
    shutdown: Option<watch::Receiver<bool>>,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct InstanceStatus {
    pub demo: bool,
    pub auth_mode: crate::ports::AuthMode,
    pub open_access_warning: bool,
}

pub struct ServeParams {
    pub addr: SocketAddr,
    pub svc: Arc<dyn ConfigService>,
    pub history: Option<Arc<dyn HistoryStore>>,
    pub narrator: Option<Arc<dyn Narrator>>,
    pub flex_events: Arc<dyn FlexEventReader>,
    pub axle_event_sources: Arc<dyn AxleEventSourceFactory>,
    pub admin: admin::AdminApiState,
    pub static_dir: Option<std::path::PathBuf>,
    pub request_policy: http_guard::RequestPolicy,
}

impl WsApi {
    pub fn new(cfg: Arc<RwLock<AppConfig>>) -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            access: None,
            instance: InstanceStatus::default(),
            shutdown: None,
            tx,
            last_snapshots: Arc::new(RwLock::new(BTreeMap::new())),
            cfg,
        }
    }

    pub fn with_access(mut self, access: Arc<AccessTracker>) -> Self { self.access = Some(access); self }

    pub fn publisher(&self) -> WsPub {
        WsPub {
            tx: self.tx.clone(),
            last_snapshots: Arc::clone(&self.last_snapshots),
        }
    }

    pub fn with_instance(mut self, instance: InstanceStatus, shutdown: watch::Receiver<bool>) -> Self {
        self.instance = instance;
        self.shutdown = Some(shutdown);
        self
    }

    pub async fn serve(self, params: ServeParams) -> anyhow::Result<()> {
        let ServeParams { addr, svc, history, narrator, flex_events, axle_event_sources, admin, static_dir, request_policy } = params;
        let rest = rest_api::routes(svc, history, narrator, flex_events, axle_event_sources);
        let shutdown = self.shutdown.clone();
        let auth = admin.cfg.clone();
        let app = self.router(rest, auth, admin, static_dir, request_policy);
        let listener = tokio::net::TcpListener::bind(addr).await?;
        tracing::info!(address = %listener.local_addr()?, "Dashboard listening");
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .with_graceful_shutdown(shutdown_requested(shutdown))
            .await?;
        Ok(())
    }

    /// The same complete router is exercised without opening a socket in tests.
    pub(crate) fn router(
        self,
        rest: Router,
        auth: Arc<RwLock<auth::AuthConfig>>,
        admin_state: admin::AdminApiState,
        static_dir: Option<std::path::PathBuf>,
        request_policy: http_guard::RequestPolicy,
    ) -> Router {
        // Cloudflare settings are fixed for the lifetime of this server.
        let verifier = {
            let guard = auth.read().unwrap();
            guard
                .cf_access
                .as_ref()
                .map(|cf| Arc::new(cf_access::CfAccessVerifier::new(&cf.team_domain, &cf.aud)))
        };
        let auth_state = AuthState { cfg: Arc::clone(&auth), verifier, access: admin_state.access.clone() };
        let status = self.instance;
        let ws = Router::new().route("/ws", get(handler)).with_state(self);
        let mut app = ws
            .merge(rest)
            .merge(admin::api_routes(admin_state))
            .route("/api/health", get(|| async { Json(serde_json::json!({"status":"ok"})) }))
            .route("/api/instance", get(move || async move { Json(status) }))
            .route("/api", get(|| async { StatusCode::NOT_FOUND }))
            .nest("/api", Router::new().fallback(|| async { StatusCode::NOT_FOUND }));
        if let Some(dir) = static_dir {
            let index = dir.join("index.html");
            let serve_dir = ServeDir::new(&dir).fallback(ServeFile::new(index));
            let static_app = Router::new().fallback_service(serve_dir).layer(from_fn(http_guard::spa_headers));
            app = app.fallback_service(static_app);
        } else {
            #[cfg(feature = "embed-ui")]
            {
                let static_app = Router::new()
                    .fallback(super::embedded_ui::serve)
                    .layer(from_fn(http_guard::spa_headers));
                app = app.fallback_service(static_app);
            }
        }
        if status.demo {
            app = app.layer(from_fn(demo_read_only));
        }
        app.layer(from_fn_with_state(auth_state, auth_context))
            .layer(from_fn_with_state(request_policy.clone(), http_guard::check_origin))
            .layer(request_policy.cors())
            .layer(from_fn_with_state(request_policy, http_guard::host_and_headers))
    }
}

async fn shutdown_requested(shutdown: Option<watch::Receiver<bool>>) {
    if let Some(mut shutdown) = shutdown {
        let _ = shutdown.wait_for(|stop| *stop).await;
    } else {
        std::future::pending().await
    }
}

async fn demo_read_only(request: Request, next: Next) -> Response {
    if matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS) {
        next.run(request).await
    } else {
        (StatusCode::FORBIDDEN, "Demo mode is read-only. Run bess-dashboard init to configure the server.").into_response()
    }
}

/// Shared state for the auth middleware: the static config plus, when Cloudflare
/// Access is configured, a JWKS-verifying token checker.
#[derive(Clone)]
struct AuthState {
    cfg: Arc<RwLock<auth::AuthConfig>>,
    verifier: Option<Arc<cf_access::CfAccessVerifier>>,
    access: Option<Arc<AccessTracker>>,
}

async fn auth_context(State(state): State<AuthState>, peer: Option<ConnectInfo<SocketAddr>>, mut request: Request, next: Next) -> Response {
    let (ingress, proxy_identity) = {
        let cfg = state.cfg.read().unwrap();
        let cidrs: Vec<_> = cfg.admin_cidrs().collect();
        let ingress = peer
            .map(|peer| auth::classify_ingress(peer.0.ip(), &cidrs))
            .unwrap_or(auth::Ingress::Other);
        let proxy_identity = ingress == auth::Ingress::Loopback
            && cfg.mode() == crate::ports::AuthMode::Network
            && cfg.trusts_loopback_proxy();
        (ingress, proxy_identity)
    };
    let identity = if proxy_identity {
        let jwt = header_owned(&request, "Cf-Access-Jwt-Assertion");
        let dev_email = header_owned(&request, "Cf-Access-Authenticated-User-Email");
        resolve_identity(&state, jwt, dev_email, request.headers()).await
    } else {
        None
    };
    let ctx = {
        let cfg = state.cfg.read().unwrap();
        let mut ctx = cfg.context(ingress, identity);
        if let Some(email) = &ctx.identity {
            ctx.site_order = cfg.site_order(email);
        }
        ctx
    };
    if let Some(email) = &ctx.identity {
        let seen = SeenRecord { time_ms: now_ms(), email: email.clone(), ip: clean_header(request.headers(), "CF-Connecting-IP", 64), country: clean_header(request.headers(), "Cf-Ipcountry", 16) };
        request.extensions_mut().insert(seen);
    }
    request.extensions_mut().insert(ctx);
    next.run(request).await
}

fn header_owned(request: &Request, name: &str) -> Option<String> {
    request.headers().get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Resolve a trusted proxy caller's identity, preferring a cryptographically
/// verified Cloudflare Access JWT and falling back to the dev-only unverified
/// email header. Fails closed: a present-but-invalid token yields no identity.
async fn resolve_identity(
    state: &AuthState,
    jwt: Option<String>,
    dev_email: Option<String>,
    headers: &axum::http::HeaderMap,
) -> Option<(String, auth::Role, auth::Scope)> {
    if let (Some(verifier), Some(token)) = (state.verifier.as_ref(), jwt.as_deref()) {
        return match verifier.verify(token).await {
            // Resolve under a short read lock, after the await — never across it.
            Ok(verified) => {
                let email = verified.email.to_lowercase();
                let resolved = state.cfg.read().unwrap().resolve_user(&email);
                observe_access(state, headers, &email, verified.issued_at_ms, resolved.is_some(), false);
                resolved.map(|(role, scope)| (email, role, scope))
            }
            Err(err) => {
                tracing::warn!("cloudflare access jwt rejected: {err}");
                None
            }
        };
    }
    // DEV ONLY: trust the unverified email header, exclusively on loopback ingress.
    let trusts_header = state.cfg.read().unwrap().cf_access.as_ref().is_some_and(|cf| cf.trust_unverified_headers);
    if trusts_header {
        if let Some(email) = dev_email {
            let email = email.to_lowercase();
            let resolved = state.cfg.read().unwrap().resolve_user(&email);
            observe_access(state, headers, &email, None, resolved.is_some(), true);
            return resolved.map(|(role, scope)| (email, role, scope));
        }
    }
    None
}

fn clean_header(headers: &axum::http::HeaderMap, name: &str, cap: usize) -> String {
    sanitise(headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default(), cap)
}
fn observe_access(state: &AuthState, headers: &axum::http::HeaderMap, email: &str, session_ms: Option<i64>, allowed: bool, dev: bool) {
    if let Some(tracker) = &state.access {
        tracker.observe(SignInRecord { time_ms: now_ms(), email: sanitise(email, 320), session_ms,
            outcome: format!("{}{}", if allowed { "ok" } else { "denied" }, if dev { "-dev" } else { "" }),
            ip: clean_header(headers, "CF-Connecting-IP", 64), country: clean_header(headers, "Cf-Ipcountry", 16), user_agent: clean_header(headers, "user-agent", 200) });
    }
}

async fn handler(ws: WebSocketUpgrade, State(api): State<WsApi>,
                 axum::Extension(ctx): axum::Extension<auth::AuthContext>,
                 seen: Option<axum::Extension<SeenRecord>>) -> Response {
    ws.on_upgrade(move |sock| client(sock, api, ctx, seen.map(|s| s.0)))
}

async fn client(mut sock: WebSocket, api: WsApi, ctx: auth::AuthContext, seen: Option<SeenRecord>) {
    let mut sites: Vec<WireSite> = {
        let cfg = api.cfg.read().unwrap();
        cfg.sites.iter().filter(|site| ctx.visible_site(&site.id)).map(WireSite::from_site).collect()
    };
    // Put the viewer's own site(s) first, in their configured order; the rest
    // keep their sites.toml order (stable sort).
    apply_site_order(&mut sites, &ctx.site_order);
    let visible: HashSet<String> = sites.iter().map(|site| site.id.clone()).collect();
    let hello = serde_json::to_string(&ServerMsg::Hello {
        sites: sites.clone(),
    })
    .unwrap();
    if sock.send(Message::Text(hello)).await.is_err() {
        return;
    }
    // Subscribe before reading the cache so a concurrent publish can only
    // produce a harmless duplicate, never a gap between replay and live data.
    let mut rx = api.tx.subscribe();
    let cached: Vec<Snapshot> = {
        let cache = api
            .last_snapshots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache
            .values()
            .filter(|snap| snapshot_in_topology(snap, &sites))
            .cloned()
            .collect()
    };
    for snap in cached {
        let Ok(msg) = serde_json::to_string(&ServerMsg::Snapshot(snap)) else {
            continue;
        };
        if sock.send(Message::Text(msg)).await.is_err() {
            return;
        }
    }
    let mut seen_tick = tokio::time::interval(std::time::Duration::from_secs(300));
    seen_tick.tick().await;
    let shutdown = shutdown_requested(api.shutdown.clone());
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => {
                let _ = sock.send(Message::Close(None)).await;
                break;
            },
            _ = seen_tick.tick(), if seen.is_some() => {
                if let (Some(tracker), Some(seen)) = (&api.access, &seen) {
                    let mut seen = seen.clone(); seen.time_ms = now_ms(); tracker.touch(seen);
                }
            },
            res = rx.recv() => match res {
                Ok(msg) => {
                    if !ctx.is_fleet_wide() {
                        let Some(site) = live_snapshot_site(&msg) else { continue; };
                        if !visible.contains(&site) { continue; }
                    }
                    if sock.send(Message::Text(msg)).await.is_err() { break }
                },
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            inc = sock.recv() => if matches!(inc, None | Some(Err(_)) | Some(Ok(Message::Close(_)))) { break },
        }
    }
}

/// ServerMsg uses an internal type tag, so Snapshot's site is a top-level field.
/// Invalid messages fail closed for scoped connections.
fn live_snapshot_site(msg: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Probe { site: String }

    serde_json::from_str::<Probe>(msg).ok().map(|probe| probe.site)
}

/// Stable-order `sites` so the viewer's preferred ids lead, in `order`'s order;
/// sites absent from `order` keep their relative position. No-op on empty order.
fn apply_site_order(sites: &mut [WireSite], order: &[String]) {
    if order.is_empty() {
        return;
    }
    sites.sort_by_key(|site| order.iter().position(|id| id == &site.id).unwrap_or(usize::MAX));
}

#[derive(Clone)]
pub struct WsPub {
    tx: broadcast::Sender<String>,
    last_snapshots: Arc<RwLock<BTreeMap<String, Snapshot>>>,
}

impl WsPublisher for WsPub {
    fn publish(&self, snap: Snapshot) {
        let key = snapshot_key(&snap);
        self.last_snapshots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, snap.clone());
        if let Ok(s) = serde_json::to_string(&ServerMsg::Snapshot(snap)) {
            let _ = self.tx.send(s);
        }
    }
}

fn snapshot_key(snap: &Snapshot) -> String {
    match &snap.battery {
        Some(battery) => format!("{}::{}::{battery}", snap.site, snap.inverter),
        None => format!("{}::{}", snap.site, snap.inverter),
    }
}

fn snapshot_in_topology(snap: &Snapshot, sites: &[WireSite]) -> bool {
    let Some(site) = sites.iter().find(|site| site.id == snap.site) else {
        return false;
    };
    let Some(inverter) = site
        .inverters
        .iter()
        .find(|inverter| inverter.id == snap.inverter)
    else {
        return false;
    };
    match &snap.battery {
        Some(battery) => inverter.batteries.iter().any(|item| item.id == *battery),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Telemetry, WireDevice, WireInverter};
    use crate::ports::ServerCfg;

    #[tokio::test]
    async fn verified_unknown_denied_invalid_token_not_recorded() {
        let store = Arc::new(super::super::access_tracker::MemoryAccessLog::default());
        let (verifier, token) = cf_access::tests::fixture("unknown@example.com");
        let state = AuthState { cfg: Arc::new(RwLock::new(auth::AuthConfig::default())), verifier: Some(Arc::new(verifier)), access: Some(Arc::new(AccessTracker::new(store.clone()))) };
        let headers = axum::http::HeaderMap::new();
        assert!(resolve_identity(&state, Some(token), None, &headers).await.is_none());
        assert_eq!(store.events.lock().unwrap().len(), 1);
        assert_eq!(store.events.lock().unwrap()[0].outcome, "denied");
        assert!(resolve_identity(&state, Some("forged".into()), Some("unknown@example.com".into()), &headers).await.is_none());
        assert_eq!(store.events.lock().unwrap().len(), 1);
        assert!(store.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn legacy_proxy_grants_verified_loopback_user_role_and_scope() {
        use axum::{body::Body, extract::connect_info::MockConnectInfo, Extension};
        use tower::ServiceExt;

        let mut cfg: auth::AuthConfig = toml::from_str(r#"
            [tailnet]

            [cf_access]
            team_domain = "access.example.com"
            aud = "example"

            [[users]]
            email = "owner@example.com"
            role = "site_owner"
            sites = ["site-a"]
        "#).unwrap();
        cfg.configure(None, None).unwrap();
        let (verifier, token) = cf_access::tests::fixture("owner@example.com");
        let state = AuthState {
            cfg: Arc::new(RwLock::new(cfg)),
            verifier: Some(Arc::new(verifier)),
            access: None,
        };
        let app = Router::new()
            .route("/", get(|Extension(ctx): Extension<auth::AuthContext>| async move {
                assert_eq!(ctx.ingress, auth::Ingress::Loopback);
                assert_eq!(ctx.identity.as_deref(), Some("owner@example.com"));
                assert_eq!(ctx.role, auth::Role::SiteOwner);
                assert_eq!(ctx.scope, auth::Scope::Sites(vec!["site-a".into()]));
                assert!(ctx.can_write_site("site-a"));
                assert!(!ctx.can_read_site("site-b"));
                StatusCode::NO_CONTENT
            }))
            .layer(from_fn_with_state(state, auth_context))
            .layer(MockConnectInfo("127.0.0.1:1234".parse::<SocketAddr>().unwrap()));
        let response = app.oneshot(
            axum::http::Request::builder()
                .header("Cf-Access-Jwt-Assertion", token)
                .body(Body::empty())
                .unwrap(),
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    fn api() -> WsApi {
        WsApi::new(Arc::new(RwLock::new(AppConfig {
            auth: None,
            tailnet: None,
            cf_access: None,
            server: ServerCfg {
                ws_addr: "127.0.0.1:0".into(),
                poll_ms: 1_000, ui_dir: None,
            },
            history: None,
            alerts: None,
            notify: None,
            narrative: None,
            sites: Vec::new(),
            orphans: Vec::new(),
            models: BTreeMap::new(),
        })))
    }

    fn snapshot(site: &str, inverter: &str, battery: Option<&str>, ts: u64) -> Snapshot {
        Snapshot {
            site: site.into(),
            inverter: inverter.into(),
            battery: battery.map(str::to_string),
            online: true,
            ts,
            telemetry: Telemetry::default(),
        }
    }

    fn cached(api: &WsApi) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, Snapshot>> {
        api.last_snapshots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn live_site_probe_matches_snapshot_wire_format_and_fails_closed() {
        let msg = serde_json::to_string(&ServerMsg::Snapshot(
            snapshot("site-a", "inv-a", None, 10),
        )).unwrap();
        assert_eq!(live_snapshot_site(&msg).as_deref(), Some("site-a"));
        for invalid in ["invalid json", r#"{"type":"snapshot"}"#, r#"{"site":null}"#] {
            assert_eq!(live_snapshot_site(invalid), None);
        }
    }

    #[test]
    fn publish_inserts_snapshot_by_unit_key() {
        let api = api();
        api.publisher()
            .publish(snapshot("site-a", "inv-a", None, 10));

        let cache = cached(&api);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache["site-a::inv-a"].ts, 10);
    }

    #[test]
    fn publish_overwrites_older_snapshot_for_same_unit() {
        let api = api();
        let publisher = api.publisher();
        publisher.publish(snapshot("site-a", "inv-a", None, 10));
        publisher.publish(snapshot("site-a", "inv-a", None, 20));

        let cache = cached(&api);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache["site-a::inv-a"].ts, 20);
    }

    #[test]
    fn publish_keeps_distinct_inverter_and_battery_units() {
        let api = api();
        let publisher = api.publisher();
        publisher.publish(snapshot("site-a", "inv-a", None, 10));
        publisher.publish(snapshot("site-a", "inv-b", None, 20));
        publisher.publish(snapshot("site-a", "inv-a", Some("battery-a"), 30));

        let cache = cached(&api);
        assert_eq!(cache.len(), 3);
        assert!(cache.contains_key("site-a::inv-a"));
        assert!(cache.contains_key("site-a::inv-b"));
        assert!(cache.contains_key("site-a::inv-a::battery-a"));
    }

    #[test]
    fn replay_filter_keeps_only_units_in_current_topology() {
        let sites = vec![WireSite {
            id: "site-a".into(),
            name: "Site A".into(),
            inverters: vec![WireInverter {
                id: "inv-a".into(),
                name: "Inverter A".into(),
                manufacturer: String::new(),
                model: String::new(),
                has_source: true,
                control_supported: false,
                batteries: vec![WireDevice {
                    id: "battery-a".into(),
                    name: "Battery A".into(),
                    manufacturer: String::new(),
                    model: String::new(),
                }],
            }],
        }];

        assert!(snapshot_in_topology(
            &snapshot("site-a", "inv-a", Some("battery-a"), 10),
            &sites
        ));
        assert!(!snapshot_in_topology(
            &snapshot("removed-site", "inv-a", None, 20),
            &sites
        ));
        assert!(!snapshot_in_topology(
            &snapshot("site-a", "removed-inverter", None, 30),
            &sites
        ));
        assert!(!snapshot_in_topology(
            &snapshot("site-a", "inv-a", Some("removed-battery"), 40),
            &sites
        ));
    }

    fn bare_site(id: &str) -> WireSite {
        WireSite { id: id.into(), name: id.into(), inverters: vec![] }
    }

    fn ids(sites: &[WireSite]) -> Vec<String> {
        sites.iter().map(|s| s.id.clone()).collect()
    }

    #[test]
    fn apply_site_order_pins_preferred_first_and_is_stable() {
        let mut sites = vec![bare_site("site-a"), bare_site("site-c"), bare_site("site-d")];
        // Owner: Site A (site-a) first, then the rest in their existing order.
        apply_site_order(&mut sites, &["site-a".into()]);
        assert_eq!(ids(&sites), vec!["site-a", "site-c", "site-d"]);

        // A preferred id not first in the list is moved to the front; others hold order.
        let mut sites = vec![bare_site("site-a"), bare_site("site-c"), bare_site("site-d")];
        apply_site_order(&mut sites, &["site-d".into()]);
        assert_eq!(ids(&sites), vec!["site-d", "site-a", "site-c"]);
    }

    #[test]
    fn apply_site_order_empty_is_noop() {
        let mut sites = vec![bare_site("a"), bare_site("b")];
        apply_site_order(&mut sites, &[]);
        assert_eq!(ids(&sites), vec!["a", "b"]);
    }
}
