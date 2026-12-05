//! Admin allow-list API for the React admin at `/?view=admin`.
//! The legacy `/admin` HTML page has been retired. The SPA handles bookmarks.
//!
//! `/api/admin/users` edits `users.toml` and optionally mirrors the email set
//! into Cloudflare Access. The API remains admin-only;
//! the React screens enforce the same role gate.
use crate::adapters::auth;
use crate::ports::AccessPolicySync;
use axum::extract::{State, Query};
use super::access_tracker::{AccessTracker, now_ms, DAY};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Json, Router};
use std::sync::{Arc, RwLock};

/// Shared state for the admin allow-list API: the live auth config, the path it
/// persists to, and an optional Cloudflare Access policy sync.
#[derive(Clone)]
pub struct AdminApiState {
    pub cfg: Arc<RwLock<auth::AuthConfig>>,
    pub users_path: std::path::PathBuf,
    pub access: Option<Arc<AccessTracker>>,
    pub policy_sync: Option<Arc<dyn AccessPolicySync>>,
}

/// Admin-only allow-list routes, used by the React admin.
pub fn api_routes(state: AdminApiState) -> Router {
    Router::new()
        .route("/api/admin/users", get(list_users).put(put_users))
        .route("/api/admin/sign-ins", get(sign_ins))
        .with_state(state)
}

#[derive(serde::Serialize)]
struct UsersResponse {
    users: Vec<auth::UserCfg>,
    /// Whether an edit will also sync the Cloudflare Access allow-list.
    cf_sync_enabled: bool,
}

#[derive(serde::Deserialize)]
struct UsersRequest {
    users: Vec<auth::UserCfg>,
}

#[derive(serde::Serialize, Debug)]
struct PutResponse {
    /// The edit was validated and written to `users.toml`.
    saved: bool,
    /// The Cloudflare Access allow-list was updated to match.
    cf_synced: bool,
    /// Present when sync was configured but failed, or was not configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    cf_note: Option<String>,
}

/// Return 404 to callers without administrative access.
async fn list_users(
    State(state): State<AdminApiState>,
    Extension(ctx): Extension<auth::AuthContext>,
) -> Result<Json<UsersResponse>, StatusCode> {
    if !ctx.is_admin() { return Err(StatusCode::NOT_FOUND); }
    let users = state.cfg.read().unwrap().users.clone();
    Ok(Json(UsersResponse { users, cf_sync_enabled: state.policy_sync.is_some() }))
}

/// Admin-only: validate, persist `users.toml`, hot-swap the live config, then
/// mirror the email set into the Cloudflare Access policy. The file is the
/// source of truth and is written first; a Cloudflare sync failure is reported
/// (`cf_synced: false`, `cf_note`) but does not fail the save.
async fn put_users(
    State(state): State<AdminApiState>,
    Extension(ctx): Extension<auth::AuthContext>,
    Json(body): Json<UsersRequest>,
) -> Result<Json<PutResponse>, (StatusCode, String)> {
    if !ctx.is_admin() { return Err((StatusCode::NOT_FOUND, "not found".into())); }

    // Validate against a clone so a bad edit never touches the live config.
    let mut next = state.cfg.read().unwrap().clone();
    next.set_users(body.users).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    next.save(&state.users_path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("saving users.toml: {e}")))?;

    // Hot-swap the live config (guard dropped before any await).
    let emails = next.all_emails();
    *state.cfg.write().unwrap() = next;

    let (cf_synced, cf_note) = match &state.policy_sync {
        Some(sync) => match sync.set_allowed_emails(&emails).await {
            Ok(()) => (true, None),
            Err(e) => {
                tracing::warn!("cloudflare access sync failed after saving users.toml: {e}");
                (false, Some(format!("saved locally; Cloudflare sync failed: {e}")))
            }
        },
        None => (false, Some("saved locally; Cloudflare sync not configured".into())),
    };
    Ok(Json(PutResponse { saved: true, cf_synced, cf_note }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::auth::{AuthContext, Ingress, Role, Scope, UserCfg};
    use std::sync::Mutex;

    /// Records the last email set it was asked to sync, or fails on demand.
    struct MockSync {
        recorded: Mutex<Option<Vec<String>>>,
        fail: bool,
    }
    #[async_trait::async_trait]
    impl AccessPolicySync for MockSync {
        async fn set_allowed_emails(&self, emails: &[String]) -> Result<(), String> {
            if self.fail { return Err("boom".into()); }
            *self.recorded.lock().unwrap() = Some(emails.to_vec());
            Ok(())
        }
    }

    fn admin_ctx() -> AuthContext {
        AuthContext { identity: None, role: Role::Admin, scope: Scope::All, ingress: Ingress::AdminNetwork, site_order: Vec::new() }
    }
    fn viewer_ctx() -> AuthContext {
        AuthContext { identity: Some("v@example.org".into()), role: Role::ReadOnly, scope: Scope::All, ingress: Ingress::Loopback, site_order: Vec::new() }
    }

    fn temp_state(sync: Option<Arc<dyn AccessPolicySync>>) -> (AdminApiState, std::path::PathBuf) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bess-admin-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("users.toml");
        let state = AdminApiState {
            cfg: Arc::new(RwLock::new(auth::AuthConfig::default())),
            users_path: path.clone(),
            policy_sync: sync,
            access: None,
        };
        (state, dir)
    }

    fn req(users: Vec<UserCfg>) -> Json<UsersRequest> { Json(UsersRequest { users }) }

    #[tokio::test]
    async fn non_admin_cannot_read_or_write() {
        let (state, dir) = temp_state(None);
        assert_eq!(
            list_users(State(state.clone()), Extension(viewer_ctx())).await.err(),
            Some(StatusCode::NOT_FOUND)
        );
        let err = put_users(State(state), Extension(viewer_ctx()), req(vec![])).await.unwrap_err();
        assert_eq!(err.0, StatusCode::NOT_FOUND);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn admin_put_persists_swaps_and_syncs() {
        let sync = Arc::new(MockSync { recorded: Mutex::new(None), fail: false });
        let (state, dir) = temp_state(Some(sync.clone()));
        let users = vec![
            UserCfg { email: "owner@example.org".into(), role: Role::ReadOnly, sites: vec!["*".into()] },
            UserCfg { email: "peter@example.org".into(), role: Role::SiteOwner, sites: vec!["site-c".into()] },
        ];
        let resp = put_users(State(state.clone()), Extension(admin_ctx()), req(users)).await.unwrap().0;
        assert!(resp.saved && resp.cf_synced && resp.cf_note.is_none());
        // File written, live config hot-swapped, and CF asked for the same set.
        assert!(state.users_path.exists());
        assert_eq!(
            state.cfg.read().unwrap().resolve_user("peter@example.org"),
            Some((Role::SiteOwner, Scope::Sites(vec!["site-c".into()])))
        );
        assert_eq!(
            sync.recorded.lock().unwrap().clone(),
            Some(vec!["owner@example.org".into(), "peter@example.org".into()])
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn admin_role_is_rejected_and_nothing_persists() {
        let (state, dir) = temp_state(None);
        let err = put_users(
            State(state.clone()),
            Extension(admin_ctx()),
            req(vec![UserCfg { email: "x@example.org".into(), role: Role::Admin, sites: vec![] }]),
        ).await.unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(!state.users_path.exists(), "a rejected edit writes nothing");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn sync_failure_still_saves_with_a_note() {
        let sync = Arc::new(MockSync { recorded: Mutex::new(None), fail: true });
        let (state, dir) = temp_state(Some(sync));
        let resp = put_users(
            State(state.clone()),
            Extension(admin_ctx()),
            req(vec![UserCfg { email: "owner@example.org".into(), role: Role::ReadOnly, sites: vec!["*".into()] }]),
        ).await.unwrap().0;
        assert!(resp.saved && !resp.cf_synced && resp.cf_note.is_some());
        assert!(state.users_path.exists(), "the file is still written when CF sync fails");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn no_sync_configured_saves_with_a_note() {
        let (state, dir) = temp_state(None);
        let resp = put_users(
            State(state.clone()),
            Extension(admin_ctx()),
            req(vec![UserCfg { email: "owner@example.org".into(), role: Role::ReadOnly, sites: vec![] }]),
        ).await.unwrap().0;
        assert!(resp.saved && !resp.cf_synced && resp.cf_note.is_some());
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[derive(serde::Deserialize, Default)]
struct SignInQuery { days: Option<i64> }
fn clamp_days(days: Option<i64>) -> i64 { days.unwrap_or(30).clamp(1, 365) }
#[derive(serde::Serialize)]
struct AccessUser {
    email: String, role: Option<auth::Role>, sites: Vec<String>,
    last_seen_ms: Option<i64>, ip: Option<String>, country: Option<String>,
}
#[derive(serde::Serialize)]
struct SignInsResponse { users: Vec<AccessUser>, sign_ins: Vec<crate::ports::SignInRecord>, truncated: bool }
async fn sign_ins(State(state): State<AdminApiState>, Extension(ctx): Extension<auth::AuthContext>, uri: axum::http::Uri) -> Result<Json<SignInsResponse>, StatusCode> {
    if !ctx.is_admin() { return Err(StatusCode::NOT_FOUND); }
    let Query(query) = Query::<SignInQuery>::try_from_uri(&uri).map_err(|_| StatusCode::BAD_REQUEST)?;
    let configured = state.cfg.read().unwrap().users.clone();
    let tracker = state.access.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let to = now_ms();
    let mut events = tracker.store.sign_ins(to - clamp_days(query.days) * DAY, to, 1001).await.map_err(|_| { super::influx::access_store::warn_storage(); StatusCode::SERVICE_UNAVAILABLE })?;
    let seen = tracker.last_seen().await.map_err(|_| { super::influx::access_store::warn_storage(); StatusCode::SERVICE_UNAVAILABLE })?;
    let mut users: std::collections::BTreeMap<String, AccessUser> = configured.into_iter().map(|u| (u.email.to_lowercase(), AccessUser { email: u.email, role: Some(u.role), sites: u.sites, last_seen_ms: None, ip: None, country: None })).collect();
    // Fetch distinct emails independently of the display cap.
    let all_events = tracker.store.sign_ins(to - clamp_days(query.days) * DAY, to, usize::MAX).await.map_err(|_| { super::influx::access_store::warn_storage(); StatusCode::SERVICE_UNAVAILABLE })?;
    for e in &all_events { users.entry(e.email.to_lowercase()).or_insert_with(|| AccessUser { email: e.email.clone(), role: None, sites: vec![], last_seen_ms: None, ip: None, country: None }); }
    for s in seen { if let Some(u) = users.get_mut(&s.email.to_lowercase()) { u.last_seen_ms = Some(s.time_ms); u.ip = Some(s.ip); u.country = Some(s.country); } }
    let mut users: Vec<_> = users.into_values().collect();
    users.sort_by(|a,b| b.last_seen_ms.cmp(&a.last_seen_ms).then(a.email.cmp(&b.email)));
    let truncated = events.len() > 1000; events.truncate(1000);
    Ok(Json(SignInsResponse { users, sign_ins: events, truncated }))
}
#[cfg(test)]
#[test]
fn days_clamp() { assert_eq!(clamp_days(None), 30); assert_eq!(clamp_days(Some(-9)), 1); assert_eq!(clamp_days(Some(999)), 365); assert_eq!(clamp_days(Some(7)), 7); }

#[cfg(test)]
mod access_tests {
    use super::*;
    use crate::adapters::access_tracker::MemoryAccessLog;
    use crate::ports::{AccessLog, SeenRecord, SignInRecord};
    #[tokio::test]
    async fn access_response_merges_sorts_and_caps_without_losing_unknown_users() {
        let store = Arc::new(MemoryAccessLog::default());
        let tracker = Arc::new(AccessTracker::new(store.clone()));
        let now = now_ms();
        for i in 0..1002 {
            store.record_sign_in(SignInRecord { time_ms: now-i, email: if i == 1001 { "denied@x".into() } else { "known@x".into() }, outcome: "denied".into(), ip: "ip".into(), country: "GB".into(), user_agent: String::new(), session_ms: Some(i) });
        }
        store.record_seen(SeenRecord { time_ms: now-100, email: "known@x".into(), ip: "old".into(), country: "GB".into() });
        tracker.observe(SignInRecord { time_ms: now, email: "known@x".into(), outcome: "ok".into(), ip: "fresh".into(), country: "GB".into(), user_agent: String::new(), session_ms: Some(9999) });
        let cfg = auth::AuthConfig { users: vec![auth::UserCfg { email: "never@x".into(), role: auth::Role::ReadOnly, sites: vec![] }, auth::UserCfg { email: "Known@X".into(), role: auth::Role::SiteOwner, sites: vec!["s".into()] }], ..Default::default() };
        let state = AdminApiState { cfg: Arc::new(RwLock::new(cfg)), users_path: std::path::PathBuf::new(), policy_sync: None, access: Some(tracker) };
        let ctx = auth::decide(auth::Ingress::AdminNetwork, None);
        let response = sign_ins(State(state.clone()), Extension(ctx), "/api/admin/sign-ins?days=999".parse().unwrap()).await.unwrap().0;
        assert!(response.truncated); assert_eq!(response.sign_ins.len(), 1000); assert_eq!(response.users.len(), 3);
        assert_eq!(response.users[0].email, "Known@X"); assert_eq!(response.users[0].ip.as_deref(), Some("fresh"));
        assert!(response.users.iter().any(|u| u.email == "denied@x" && u.role.is_none()));
        assert!(response.users.iter().any(|u| u.email == "never@x" && u.last_seen_ms.is_none()));
        let denied = sign_ins(State(state), Extension(auth::decide(auth::Ingress::Other, None)), "/api/admin/sign-ins?days=invalid".parse().unwrap()).await.err();
        assert_eq!(denied, Some(StatusCode::NOT_FOUND));
    }
}
