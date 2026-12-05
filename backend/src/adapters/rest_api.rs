//! REST API for the platform features (Plants, Devices, Analysis, Alerts,
//! Reports) plus live plant CRUD. Mounted alongside `/ws`. Read responses are
//! derived from the live configuration and connected sources. Historical views
//! return `501 Not Implemented` until backed by recorded telemetry.
//! Writes go through the `ConfigService` port → persist + hot-reload.
use crate::adapters::auth;
use crate::adapters::foxess::{
    validate_schedule_group, FoxessScheduleGroup, FoxessSettings,
};
use crate::adapters::registry::SchedulerControlFactory;
use crate::domain::{
    event_to_schedule, resolve_secret, Alert, AlertRule, AxleEvent, AxleEventState, DataSource,
    Device, FlexEventKind, FlexParticipation, Inverter, MoneyBreakerStatus, Plant, ScheduleIntent, Site, SiteMeta, VppSettings,
};
use crate::ports::{
    AlertRecord, AxleEventSourceFactory, ConfigService, FieldStats, FlexAuditRecord,
    FlexEventReader, HistoryStore, ModelMap, Narrator, OctopusRefusal, SchedulerControl, SchedulerDeleteError, SchedulerMutationResult,
    SchedulerUpsertError, SeriesPoint, SeriesQuery,
};
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRef, Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "octopus_integration.rs"]
pub(crate) mod octopus_integration;
use octopus_integration::IntegrationRuntime;

type Svc = Arc<dyn ConfigService>;
type History = Option<Arc<dyn HistoryStore>>;
type Narration = Option<Arc<dyn Narrator>>;
type FlexEvents = Arc<dyn FlexEventReader>;
type AxleEventSources = Arc<dyn AxleEventSourceFactory>;

/// 403 unless the context is admin.
fn require_admin(ctx: &auth::AuthContext) -> Result<(), StatusCode> {
    if ctx.is_admin() { Ok(()) } else { Err(StatusCode::FORBIDDEN) }
}
/// 404 unless the context may READ this site (hides existence of out-of-scope sites).
fn require_read(ctx: &auth::AuthContext, site: &str) -> Result<(), StatusCode> {
    if ctx.can_read_site(site) { Ok(()) } else { Err(StatusCode::NOT_FOUND) }
}
/// 404 if the site is not even readable, else 403 if readable but not writable.
fn require_write(ctx: &auth::AuthContext, site: &str) -> Result<(), StatusCode> {
    if !ctx.can_read_site(site) { Err(StatusCode::NOT_FOUND) }
    else if !ctx.can_write_site(site) { Err(StatusCode::FORBIDDEN) }
    else { Ok(()) }
}

fn shadow_write_forbidden(svc: &Svc) -> Result<(), (StatusCode, String)> {
    if svc.is_shadow() {
        Err((StatusCode::FORBIDDEN, "shadow instances are read-only".into()))
    } else { Ok(()) }
}

#[derive(Clone)]
struct ApiState {
    svc: Svc,
    history: History,
    narrator: Narration,
    flex_events: FlexEvents,
    axle_event_sources: AxleEventSources,
    axle_events_cache: Arc<AxleEventsCache>,
    integration: Arc<IntegrationRuntime>,
}

impl FromRef<ApiState> for Arc<IntegrationRuntime> {
    fn from_ref(state: &ApiState) -> Self { state.integration.clone() }
}

impl FromRef<ApiState> for Svc {
    fn from_ref(state: &ApiState) -> Self {
        Arc::clone(&state.svc)
    }
}

impl FromRef<ApiState> for History {
    fn from_ref(state: &ApiState) -> Self {
        state.history.clone()
    }
}

impl FromRef<ApiState> for Narration {
    fn from_ref(state: &ApiState) -> Self {
        state.narrator.clone()
    }
}

impl FromRef<ApiState> for FlexEvents {
    fn from_ref(state: &ApiState) -> Self {
        Arc::clone(&state.flex_events)
    }
}

impl FromRef<ApiState> for AxleEventSources {
    fn from_ref(state: &ApiState) -> Self {
        Arc::clone(&state.axle_event_sources)
    }
}

impl FromRef<ApiState> for Arc<AxleEventsCache> {
    fn from_ref(state: &ApiState) -> Self {
        Arc::clone(&state.axle_events_cache)
    }
}

const FOXESS_SETTINGS_TTL: Duration = Duration::from_secs(60);
const AXLE_EVENTS_TTL: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct CachedFoxessSettings {
    fetched_at: Instant,
    settings: FoxessSettings,
}

struct FoxessSettingsCache {
    ttl: Duration,
    entries: RwLock<HashMap<String, CachedFoxessSettings>>,
}

impl FoxessSettingsCache {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: RwLock::new(HashMap::new()),
        }
    }

    fn get(&self, plant_id: &str) -> Option<FoxessSettings> {
        let entries = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries
            .get(plant_id)
            .filter(|entry| entry.fetched_at.elapsed() < self.ttl)
            .map(|entry| entry.settings.clone())
    }

    fn insert(&self, plant_id: &str, settings: FoxessSettings) {
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.insert(
            plant_id.to_owned(),
            CachedFoxessSettings {
                fetched_at: Instant::now(),
                settings,
            },
        );
    }

    fn invalidate(&self, plant_id: &str) {
        let mut entries = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.remove(plant_id);
    }

    async fn get_or_fetch<E, F, Fut>(&self, plant_id: &str, fetch: F) -> Result<FoxessSettings, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<FoxessSettings, E>>,
    {
        if let Some(settings) = self.get(plant_id) {
            return Ok(settings);
        }

        // No lock is held across the outbound request, so concurrent misses
        // cannot deadlock the cache. Only a successful result is inserted.
        let settings = fetch().await?;
        self.insert(plant_id, settings.clone());
        Ok(settings)
    }
}

fn foxess_settings_cache() -> &'static FoxessSettingsCache {
    static CACHE: OnceLock<FoxessSettingsCache> = OnceLock::new();
    CACHE.get_or_init(|| FoxessSettingsCache::new(FOXESS_SETTINGS_TTL))
}

#[derive(Clone)]
struct CachedAxleEvents {
    fetched_at: Instant,
    result: Result<Vec<AxleEvent>, String>,
}

struct AxleEventsCache {
    ttl: Duration,
    entries: RwLock<HashMap<String, CachedAxleEvents>>,
}

impl AxleEventsCache {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: RwLock::new(HashMap::new()),
        }
    }

    fn get(&self, plant_id: &str) -> Option<Result<Vec<AxleEvent>, String>> {
        let entries = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries
            .get(plant_id)
            .filter(|entry| entry.fetched_at.elapsed() < self.ttl)
            .map(|entry| entry.result.clone())
    }

    fn insert(&self, plant_id: &str, result: Result<Vec<AxleEvent>, String>) {
        self.entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                plant_id.to_owned(),
                CachedAxleEvents {
                    fetched_at: Instant::now(),
                    result,
                },
            );
    }

    async fn get_or_fetch<F, Fut>(&self, plant_id: &str, fetch: F) -> Result<Vec<AxleEvent>, String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Vec<AxleEvent>, String>>,
    {
        if let Some(result) = self.get(plant_id) {
            return result;
        }
        // Cache failed responses too: dashboard polling must not hammer Axle.
        let result = fetch().await;
        self.insert(plant_id, result.clone());
        result
    }
}

/// REST routes for the feature endpoints + plant CRUD, with the config service
/// applied as shared state.
pub fn routes(
    svc: Svc,
    history: History,
    narrator: Narration,
    flex_events: FlexEvents,
    axle_event_sources: AxleEventSources,
) -> Router {
    routes_with_integration(svc, history, narrator, flex_events, axle_event_sources, Arc::new(IntegrationRuntime::default()))
}

pub(crate) fn routes_with_integration(
    svc: Svc, history: History, narrator: Narration, flex_events: FlexEvents,
    axle_event_sources: AxleEventSources, integration: Arc<IntegrationRuntime>,
) -> Router {
    Router::new()
        .route("/api/me", get(get_me))
        .route("/api/plants", get(list_plants).post(create_plant))
        .route("/api/plants/:id", post(update_plant).delete(delete_plant))
        .route(
            "/api/plants/:id/alert-rules",
            get(get_alert_rules).put(put_alert_rules),
        )
        .route("/api/plants/:id/vpp", get(get_vpp).put(put_vpp))
        .route("/api/plants/:id/foxess-settings", get(get_foxess_settings))
        .route(
            "/api/plants/:id/foxess-scheduler/flag",
            post(set_foxess_scheduler_flag),
        )
        .route(
            "/api/plants/:id/foxess-scheduler/groups",
            put(upsert_foxess_scheduler_group).delete(delete_foxess_scheduler_group),
        )
        .route("/api/plants/:id/octopus/events", get(octopus_events_response))
        .route("/api/plants/:id/octopus/policy", put(put_octopus_policy))
        .route("/api/plants/:id/octopus/integration", get(octopus_integration::get_integration))
        .route("/api/plants/:id/octopus/settings", put(octopus_integration::put_settings))
        .route("/api/plants/:id/octopus/api-key", put(octopus_integration::put_key).delete(octopus_integration::delete_key))
        .route("/api/plants/:id/octopus", post(octopus_integration::setup).delete(octopus_integration::disconnect))
        .route("/api/plants/:id/money-breaker/reset", post(reset_money_breaker))
        .route("/api/plants/:id/axle/events", get(get_axle_events))
        .route("/api/plants/:id/devices", get(plant_devices))
        .route("/api/plants/:id/analysis", get(plant_analysis))
        .route("/api/plants/:id/report", get(plant_report))
        .route("/api/plants/:id/energy/today", get(energy_today))
        .route("/api/history", get(history_series))
        .route("/api/devices", get(all_devices))
        .route("/api/alerts", get(list_alerts))
        .route("/api/models", get(list_models))
        .route("/api/models/:name", put(upsert_model).delete(delete_model))
        .route("/api/inverters/:id/source", get(get_source).put(put_source))
        .with_state(ApiState {
            svc,
            history,
            narrator,
            flex_events,
            axle_event_sources,
            axle_events_cache: Arc::new(AxleEventsCache::new(AXLE_EVENTS_TTL)),
            integration,
        })
}

// --- read handlers ----------------------------------------------------------

#[derive(Serialize)]
struct MeResponse {
    role: auth::Role,
    email: Option<String>,
    sites: Vec<String>,
    ingress: auth::Ingress,
}

async fn get_me(Extension(ctx): Extension<auth::AuthContext>) -> Json<MeResponse> {
    let sites = match ctx.scope {
        auth::Scope::All => vec!["*".into()],
        auth::Scope::Sites(sites) => sites,
    };
    Json(MeResponse { role: ctx.role, email: ctx.identity, sites, ingress: ctx.ingress })
}

async fn list_plants(Extension(ctx): Extension<auth::AuthContext>, State(svc): State<Svc>) -> Json<Vec<Plant>> {
    Json(svc.snapshot().sites.iter().filter(|site| ctx.visible_site(&site.id)).map(build_plant).collect())
}

async fn plant_devices(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
) -> Result<Json<Vec<Device>>, StatusCode> {
    require_read(&ctx, &id)?;
    let cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter()
        .find(|s| s.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(build_devices(site)))
}

/// Read the current work mode and scheduler directly from the configured
/// FoxESS Cloud source. This is deliberately read-only: dashboard display
/// cannot alter a live inverter schedule.
async fn get_foxess_settings(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(events): State<FlexEvents>,
) -> Result<Json<FoxessSettings>, (StatusCode, String)> {
    require_read(&ctx, &id).map_err(|code| (code, "not found".to_owned()))?;
    let cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter()
        .find(|s| s.id == id)
        .ok_or((StatusCode::NOT_FOUND, format!("no plant {id:?}")))?;
    let control = SchedulerControlFactory::target(site).and_then(SchedulerControlFactory::build)
        .ok_or((StatusCode::CONFLICT, "plant has no controllable inverter".into()))?;
    let mut settings = foxess_settings_cache()
        .get_or_fetch(&id, || control.settings())
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    let temporary = events.temporary_scheduler_groups(&id);
    for group in &mut settings.groups {
        group.temporary = temporary
            .iter()
            .any(|receipt| control.receipt_matches_display(receipt, group));
    }
    Ok(Json(settings))
}

#[derive(Deserialize)]
struct SchedulerFlagInput {
    enabled: bool,
}

#[derive(Debug, Serialize)]
struct SchedulerMutationResponse {
    applied: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct SchedulerGroupUpsertInput {
    original: Option<FoxessScheduleGroup>,
    replacement: FoxessScheduleGroup,
}

struct ManualSchedulerControl {
    adapter: Arc<dyn SchedulerControl>,
    dry_run: bool,
}

fn foxess_scheduler_control(site: &Site) -> Result<ManualSchedulerControl, (StatusCode, String)> {
    let adapter = SchedulerControlFactory::target(site).and_then(SchedulerControlFactory::build)
        .ok_or((StatusCode::NOT_IMPLEMENTED, "plant has no controllable inverter".into()))?;
    // Manual actions are authorized by the handler. The site automation's
    // dry-run policy only governs unattended work.
    Ok(ManualSchedulerControl { adapter, dry_run: false })
}

async fn set_foxess_scheduler_flag(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(history): State<History>,
    input: Result<Json<SchedulerFlagInput>, JsonRejection>,
) -> Result<Json<SchedulerMutationResponse>, (StatusCode, String)> {
    require_write(&ctx, &id).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    let Json(input) = input.map_err(|error| (StatusCode::BAD_REQUEST, error.body_text()))?;
    let cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter()
        .find(|site| site.id == id)
        .ok_or((StatusCode::NOT_FOUND, format!("no plant {id:?}")))?;
    let control = match foxess_scheduler_control(site) {
        Ok(control) => control,
        Err(error) => {
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_flag",
                "failed",
                // Manual control, so never a dry run — see `foxess_scheduler_control`.
                false,
                &error.1,
            );
            return Err(error);
        }
    };
    let details = format!("enabled={}", input.enabled);
    match control.adapter.set_enabled(input.enabled, control.dry_run)
    .await
    {
        Ok(result) => {
            let applied = result == SchedulerMutationResult::Applied;
            if applied {
                foxess_settings_cache().invalidate(&id);
            }
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_flag",
                if applied { "applied" } else { "dry_run" },
                control.dry_run,
                &details,
            );
            Ok(Json(SchedulerMutationResponse { applied }))
        }
        Err(error) => {
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_flag",
                "failed",
                control.dry_run,
                &format!("{details}; {error}"),
            );
            Err((StatusCode::SERVICE_UNAVAILABLE, error.to_string()))
        }
    }
}

async fn delete_foxess_scheduler_group(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(history): State<History>,
    input: Result<Json<FoxessScheduleGroup>, JsonRejection>,
) -> Result<Json<SchedulerMutationResponse>, (StatusCode, String)> {
    require_write(&ctx, &id).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    let Json(group) = input.map_err(|error| (StatusCode::BAD_REQUEST, error.body_text()))?;
    validate_scheduler_group_identity(&group).map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    let cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter()
        .find(|site| site.id == id)
        .ok_or((StatusCode::NOT_FOUND, format!("no plant {id:?}")))?;
    let control = match foxess_scheduler_control(site) {
        Ok(control) => control,
        Err(error) => {
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_group_delete",
                "failed",
                // Manual control, so never a dry run — see `foxess_scheduler_control`.
                false,
                &error.1,
            );
            return Err(error);
        }
    };
    let details = serde_json::to_string(&group).unwrap_or_else(|_| "{}".into());
    match control.adapter.delete_group(&group, control.dry_run)
    .await
    {
        Ok(result) => {
            let applied = result == SchedulerMutationResult::Applied;
            if applied {
                foxess_settings_cache().invalidate(&id);
            }
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_group_delete",
                if applied { "removed" } else { "dry_run" },
                control.dry_run,
                &details,
            );
            Ok(Json(SchedulerMutationResponse { applied }))
        }
        Err(SchedulerDeleteError::Rejected(error)) => {
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_group_delete",
                "rejected",
                control.dry_run,
                &format!("{details}; {error}"),
            );
            Err((StatusCode::BAD_REQUEST, error))
        }
        Err(SchedulerDeleteError::Upstream(error)) => {
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_group_delete",
                "failed",
                control.dry_run,
                &format!("{details}; {error}"),
            );
            Err((StatusCode::SERVICE_UNAVAILABLE, error.to_string()))
        }
    }
}

async fn upsert_foxess_scheduler_group(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(history): State<History>,
    input: Result<Json<SchedulerGroupUpsertInput>, JsonRejection>,
) -> Result<Json<SchedulerMutationResponse>, (StatusCode, String)> {
    require_write(&ctx, &id).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    let Json(input) = input.map_err(|error| (StatusCode::BAD_REQUEST, error.body_text()))?;
    if let Some(original) = &input.original {
        validate_scheduler_group_identity(original)
            .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    }
    validate_schedule_group(&input.replacement)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    let cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter()
        .find(|site| site.id == id)
        .ok_or((StatusCode::NOT_FOUND, format!("no plant {id:?}")))?;
    let control = match foxess_scheduler_control(site) {
        Ok(control) => control,
        Err(error) => {
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_group_upsert",
                "failed",
                false,
                &error.1,
            );
            return Err(error);
        }
    };
    let details = serde_json::to_string(&input).unwrap_or_else(|_| "{}".into());
    match control.adapter.upsert_group(input.original.as_ref(), &input.replacement, control.dry_run)
    .await
    {
        Ok(result) => {
            let applied = result == SchedulerMutationResult::Applied;
            if applied {
                foxess_settings_cache().invalidate(&id);
            }
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_group_upsert",
                if applied { "applied" } else { "dry_run" },
                control.dry_run,
                &details,
            );
            Ok(Json(SchedulerMutationResponse { applied }))
        }
        Err(SchedulerUpsertError::Rejected(error)) => {
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_group_upsert",
                "rejected",
                control.dry_run,
                &format!("{details}; {error}"),
            );
            Err((StatusCode::BAD_REQUEST, error))
        }
        Err(SchedulerUpsertError::Upstream(error)) => {
            record_scheduler_audit(
                history.as_deref(),
                &id,
                "scheduler_group_upsert",
                "failed",
                control.dry_run,
                &format!("{details}; {error}"),
            );
            Err((StatusCode::SERVICE_UNAVAILABLE, error.to_string()))
        }
    }
}

fn validate_scheduler_group_identity(group: &FoxessScheduleGroup) -> Result<(), String> {
    if group.start_hour > 23
        || group.end_hour > 23
        || group.start_minute > 59
        || group.end_minute > 59
    {
        return Err("scheduler group contains an invalid time".into());
    }
    let start = u16::from(group.start_hour) * 60 + u16::from(group.start_minute);
    let end = u16::from(group.end_hour) * 60 + u16::from(group.end_minute);
    if start >= end {
        return Err("scheduler group is empty or crosses midnight".into());
    }
    if group.work_mode.trim().is_empty() {
        return Err("scheduler group work mode is required".into());
    }
    Ok(())
}

fn record_scheduler_audit(
    history: Option<&dyn HistoryStore>,
    site: &str,
    action: &str,
    outcome: &str,
    dry_run: bool,
    details: &str,
) {
    if let Some(history) = history {
        history.record_flex_audit(FlexAuditRecord {
            site: site.to_owned(),
            event_code: "dashboard_manual".into(),
            action: action.to_owned(),
            outcome: outcome.to_owned(),
            dry_run,
            details: details.to_owned(),
            ts_ms: now_ms(),
        });
    }
}

/// The panel has to tell an owner whether a planned action will actually reach
/// the inverter. `dry_run` and `auto_join` are site-level facts, not per-event,
/// so they belong on the envelope: a bare array left the UI unable to say
/// whether it was describing a plan or a commitment.
#[derive(Debug, Serialize)]
struct OctopusEventsResponse {
    provider: String,
    control_supported: bool,
    timezone: String,
    credits: Option<crate::ports::OctopusCredits>,
    dry_run: bool,
    auto_join: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    scheduler_wipe_warnings: Vec<String>,
    policy_warnings: Vec<String>,
    policy_notices: Vec<String>,
    money_breaker: MoneyBreakerStatus,
    events: Vec<OctopusEventResponse>,
}

#[derive(Debug, Serialize)]
struct OctopusEventResponse {
    code: String,
    name: String,
    start_ms: i64,
    end_ms: i64,
    kind: FlexEventKind,
    provider: String,
    upstream_confirmed: bool,
    joined: bool,
    octopus_confirmed: bool,
    capacity_status: crate::domain::FlexCapacityStatus,
    reward_points_per_kwh: Option<i64>,
    /// True only for the one most-recent completed event retained for context.
    finished: bool,
    intended_action: Option<ScheduleIntent>,
    will_change_inverter: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    intent_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refusal: Option<OctopusRefusal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    write_failure: Option<String>,
}

#[derive(Deserialize)]
struct OctopusEventsQuery {
    #[serde(default)]
    allow_unconfigured: bool,
}

async fn octopus_events_response(
    ctx: Extension<auth::AuthContext>,
    id: Path<String>,
    svc: State<Svc>,
    events: State<FlexEvents>,
    Query(query): Query<OctopusEventsQuery>,
) -> Response {
    match get_octopus_events(ctx, id, svc, events).await {
        Err((StatusCode::NOT_IMPLEMENTED, _)) if query.allow_unconfigured => {
            StatusCode::NO_CONTENT.into_response()
        }
        response => response.into_response(),
    }
}

/// Return the supervisor's latest poll so REST cannot multiply upstream quota
/// use. Missing per-site Octopus config is 501; a failed/latest-missing poll
/// is 503. The response is deliberately assembled from event + policy only and
/// can never contain the Octopus API key.
async fn get_octopus_events(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(events): State<FlexEvents>,
) -> Result<Json<OctopusEventsResponse>, (StatusCode, String)> {
    require_read(&ctx, &id).map_err(|code| (code, "not found".to_owned()))?;
    let cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter()
        .find(|site| site.id == id)
        .ok_or((StatusCode::NOT_FOUND, format!("no plant {id:?}")))?;
    let Some(policy) = site.flex_policy() else {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "No energy provider is configured for this plant".into(),
        ));
    };
    let now = now_ms();
    let control_supported = SchedulerControlFactory::target(site).is_some();
    let response = visible_octopus_events(
        &events
            .events_for_site(&id)
            .map_err(|error| (StatusCode::SERVICE_UNAVAILABLE, error))?,
        now,
    )
    .into_iter()
    .map(|(event, finished)| {
        let (intended_action, intent_error) = match event_to_schedule(&event, policy) {
            Ok(_) if event.kind.participation() == FlexParticipation::CapacityBooking && (!event.joined || !event.octopus_confirmed) => (None, None),
            Ok(intent) => (Some(intent), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let key = event.state_key();
        let refusal = events.octopus_refusal(&id, &key);
        let write_failure = events.scheduler_write_failure(&id, &key);
        let upstream_confirmed = event.confirmed_upstream();
        OctopusEventResponse {
            provider: event.provider,
            code: event.code,
            name: event.name,
            start_ms: event.start_ms,
            end_ms: event.end_ms,
            kind: event.kind,
            joined: event.joined,
            octopus_confirmed: event.octopus_confirmed,
            upstream_confirmed,
            capacity_status: event.capacity_status,
            reward_points_per_kwh: event.reward_points_per_kwh,
            finished,
            will_change_inverter: matches!(&intended_action, Some(ScheduleIntent::Group(_))),
            intended_action,
            intent_error,
            refusal,
            write_failure,
        }
    })
    .collect();
    let advisories = site.octopus.as_ref()
        .map(|_| crate::domain::policy_warnings(policy)).unwrap_or_default();
    Ok(Json(OctopusEventsResponse {
        provider: site.energy_provider.as_ref().map_or_else(|| "octopus".into(), |config| config.kind.clone()),
        control_supported,
        timezone: policy.timezone.clone(),
        credits: events.credits_for_site(&id),
        dry_run: policy.dry_run,
        auto_join: policy.auto_join,
        scheduler_wipe_warnings: events.scheduler_wipe_warnings(&id),
        policy_warnings: advisories.warnings,
        policy_notices: advisories.notices,
        money_breaker: events.money_breaker_status(&id).unwrap_or(MoneyBreakerStatus {
            armed: true,
            ..MoneyBreakerStatus::default()
        }),
        events: response,
    }))
}

/// Clearing a trip is intentionally a separate, explicit owner action. The
/// frontend requires a confirmation before calling it; this endpoint never
/// recreates a scheduler group or changes policy configuration.
async fn reset_money_breaker(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(events): State<FlexEvents>,
) -> Result<Json<MoneyBreakerStatus>, (StatusCode, String)> {
    require_write(&ctx, &id).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    let cfg = svc.snapshot();
    if !cfg.sites.iter().any(|site| site.id == id) {
        return Err((StatusCode::NOT_FOUND, format!("no plant {id:?}")));
    }
    events.reset_money_breaker(&id)
        .map(Json)
        .map_err(|error| (StatusCode::CONFLICT, error))
}

#[derive(Debug, Serialize)]
struct AxleEventsResponse {
    configured: bool,
    events: Vec<AxleEventResponse>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct AxleEventResponse {
    start_ms: i64,
    end_ms: i64,
    direction: crate::domain::AxleDirection,
    opted_out: bool,
    state: AxleEventState,
    updated_at_ms: Option<i64>,
}

/// Read the Axle event projection only. Axle writes scheduler groups through
/// its own integration; this handler never invokes FoxESS control or flex
/// schedule mapping paths.
async fn get_axle_events(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(sources): State<AxleEventSources>,
    State(cache): State<Arc<AxleEventsCache>>,
) -> Result<Json<AxleEventsResponse>, (StatusCode, String)> {
    require_read(&ctx, &id).map_err(|code| (code, "not found".to_owned()))?;
    let cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter()
        .find(|site| site.id == id)
        .ok_or((StatusCode::NOT_FOUND, format!("no plant {id:?}")))?;
    let Some(vpp) = site
        .vpp
        .as_ref()
        .filter(|vpp| !vpp.axle_api_key.trim().is_empty())
    else {
        return Ok(Json(AxleEventsResponse {
            configured: false,
            events: vec![],
            error: None,
        }));
    };
    let api_key = resolve_secret(&vpp.axle_api_key);
    if api_key.trim().is_empty() {
        return Ok(Json(AxleEventsResponse {
            configured: true,
            events: vec![],
            error: Some("Axle API-key reference is unset or empty".into()),
        }));
    }

    let response = cache
        .get_or_fetch(&id, || {
            let api_key = api_key.clone();
            let sources = Arc::clone(&sources);
            async move {
                let source = sources.source(api_key)?;
                source.events().await
            }
        })
        .await;
    let now = now_ms();
    match response {
        Ok(events) => Ok(Json(AxleEventsResponse {
            configured: true,
            events: events
                .into_iter()
                .filter_map(|event| {
                    let state = event.state_at(now);
                    (state != AxleEventState::Ended).then_some(AxleEventResponse {
                        start_ms: event.start_ms,
                        end_ms: event.end_ms,
                        direction: event.direction,
                        opted_out: event.opted_out,
                        state,
                        updated_at_ms: event.updated_at_ms,
                    })
                })
                .collect(),
            error: None,
        })),
        Err(error) => Ok(Json(AxleEventsResponse {
            configured: true,
            events: vec![],
            error: Some(redact_axle_error(error, &api_key)),
        })),
    }
}

fn redact_axle_error(error: String, api_key: &str) -> String {
    if api_key.is_empty() {
        error
    } else {
        error.replace(api_key, "[redacted]")
    }
}

/// Keep all current/future events and one completed event, so a correctly
/// configured account never looks broken merely because it has no upcoming
/// promotion. Ordering is stable for a given cache result.
fn visible_octopus_events(
    events: &[crate::domain::FlexEvent],
    now_ms: i64,
) -> Vec<(crate::domain::FlexEvent, bool)> {
    let latest_finished =
        events
            .iter()
            .filter(|event| event.end_ms <= now_ms)
            .max_by(|left, right| {
                (left.end_ms, left.start_ms, &left.code).cmp(&(
                    right.end_ms,
                    right.start_ms,
                    &right.code,
                ))
            });
    let mut visible = events
        .iter()
        .filter(|event| event.end_ms > now_ms)
        .cloned()
        .map(|event| (event, false))
        .collect::<Vec<_>>();
    if let Some(event) = latest_finished {
        visible.push((event.clone(), true));
    }
    visible.sort_by(|(left, _), (right, _)| {
        (left.start_ms, left.end_ms, &left.code).cmp(&(right.start_ms, right.end_ms, &right.code))
    });
    visible
}

/// All devices across every site PLUS the orphan pool. Orphans carry
/// `assigned = false` and an empty `plant`; batteries carry their parent
/// inverter id. Feeds the Devices table (sortable/filterable).
async fn all_devices(Extension(ctx): Extension<auth::AuthContext>, State(svc): State<Svc>) -> Json<Vec<Device>> {
    let cfg = svc.snapshot();
    let mut out: Vec<Device> = cfg.sites.iter().flat_map(build_devices).collect();
    for inv in &cfg.orphans {
        out.extend(inverter_devices(inv, None));
    }
    out.retain(|device| ctx.visible_site(&device.plant));
    Json(out)
}

async fn plant_analysis(Extension(ctx): Extension<auth::AuthContext>, Path(id): Path<String>, State(_svc): State<Svc>) -> StatusCode {
    if !ctx.can_read_site(&id) { return StatusCode::NOT_FOUND; }
    // Historical analysis was generated from a deterministic seed. It is not
    // exposed until the HistoryStore contains genuine readings.
    StatusCode::NOT_IMPLEMENTED
}

/// A site's energy figures for the current local day, each re-anchored to the
/// day's local midnight so they reset at midnight. kWh values are `None` when
/// the counter was never recorded in the window.
#[derive(Serialize)]
struct SiteEnergyToday {
    site: String,
    timezone: String,
    day_start_ms: i64,
    as_of_ms: i64,
    grid_consumption_kwh: Option<f64>,
    solar_generation_kwh: Option<f64>,
    inverter_generation_kwh: Option<f64>,
    fault_count: u64,
}

/// The configured timezone for a site (its Octopus policy), defaulting to the
/// UK fleet's `Europe/London` when the site has no Octopus config.
fn site_timezone(svc: &Svc, site_id: &str) -> String {
    svc.snapshot()
        .sites
        .iter()
        .find(|s| s.id == site_id)
        .and_then(|s| s.octopus.as_ref())
        .map(|o| o.timezone.clone())
        .unwrap_or_else(|| "Europe/London".to_string())
}

/// `[local midnight today, now]` as epoch-ms in the given IANA timezone. Falls
/// back to Europe/London, then to 24h-ago, so it can never panic.
fn local_day_window(timezone: &str) -> (i64, i64) {
    use chrono::{Datelike, TimeZone};
    use std::str::FromStr;
    let now = chrono::Utc::now();
    let tz = chrono_tz::Tz::from_str(timezone).unwrap_or(chrono_tz::Europe::London);
    let local = now.with_timezone(&tz);
    let start = tz
        .with_ymd_and_hms(local.year(), local.month(), local.day(), 0, 0, 0)
        .single()
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|| now.timestamp_millis() - 86_400_000);
    (start, now.timestamp_millis())
}

/// Per-site energy totals for today (grid consumption, solar generation,
/// inverter yield) plus today's fault count. kWh figures are counter deltas
/// since local midnight, except meter2 solar, which integrates raw kW history.
/// Faults are the day's `fault`-severity alert raises.
async fn energy_today(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(history): State<History>,
    State(svc): State<Svc>,
) -> Result<Json<SiteEnergyToday>, (StatusCode, String)> {
    require_read(&ctx, &id).map_err(|code| (code, "not found".to_owned()))?;
    validate_history_id(&id)?;
    let Some(history) = history else {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "history store is not configured".into(),
        ));
    };
    let timezone = site_timezone(&svc, &id);
    let (day_start_ms, as_of_ms) = local_day_window(&timezone);

    let solar_field = if svc.snapshot().sites.iter().any(|site| {
        site.id == id && site.uses_meter2_solar()
    })
    {
        "meterPower2"
    } else {
        "PVEnergyTotal"
    };
    let totals = history
        .daily_counter_totals(
            &id,
            day_start_ms,
            as_of_ms,
            &["gridConsumption", solar_field, "generation"],
        )
        .await
        .map_err(history_error)?;

    let alerts = history
        .alert_history(Some(&id), day_start_ms, as_of_ms)
        .await
        .map_err(history_error)?;
    let fault_count = alerts
        .iter()
        .filter(|a| a.active && a.severity == "fault")
        .count() as u64;

    Ok(Json(SiteEnergyToday {
        site: id,
        timezone,
        day_start_ms,
        as_of_ms,
        grid_consumption_kwh: totals.get("gridConsumption").copied(),
        solar_generation_kwh: totals.get(solar_field).copied(),
        inverter_generation_kwh: totals.get("generation").copied(),
        fault_count,
    }))
}

#[derive(Deserialize)]
struct HistoryQuery {
    site: String,
    battery: Option<String>,
    fields: String,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    window_s: Option<u64>,
}

async fn history_series(
    Extension(ctx): Extension<auth::AuthContext>,
    State(history): State<History>,
    State(svc): State<Svc>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<Vec<SeriesPoint>>, (StatusCode, String)> {
    require_read(&ctx, &query.site).map_err(|code| (code, "not found".to_owned()))?;
    validate_history_id(&query.site)?;
    if let Some(battery) = &query.battery {
        validate_history_id(battery)?;
    }
    let fields = query
        .fields
        .split(',')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if fields.iter().any(|field| field.is_empty() || field.len() > 64
        || !field.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')) {
        return Err((
            StatusCode::BAD_REQUEST,
            "fields must be 1-64 ASCII letters, digits or underscores".into(),
        ));
    }
    if let Some(battery) = &query.battery {
        let cfg = svc.snapshot();
        let belongs = cfg.sites.iter().filter(|site| site.id == query.site)
            .flat_map(|site| &site.inverters).flat_map(|inverter| &inverter.batteries)
            .any(|item| item.id == *battery);
        if !belongs { return Err((StatusCode::NOT_FOUND, "not found".into())); }
    }
    let Some(history) = history else {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "history store is not configured".into(),
        ));
    };
    let (from_ms, to_ms) = history_window(query.from_ms, query.to_ms)?;
    history
        .series(SeriesQuery {
            site: query.site,
            battery: query.battery,
            fields,
            from_ms,
            to_ms,
            window_s: query.window_s.unwrap_or(60),
        })
        .await
        .map(Json)
        .map_err(history_error)
}

#[derive(Default, Deserialize)]
struct ReportQuery {
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    format: Option<String>,
    #[serde(default)]
    narrative: bool,
}

#[derive(Serialize)]
struct PlantReport {
    plant: String,
    from_ms: i64,
    to_ms: i64,
    stats: BTreeMap<String, ReportField>,
    alert_counts: BTreeMap<String, u64>,
    /// Absent unless `?narrative=true` and a reachable narrator produced one.
    /// A failed summary never fails the report — the figures are the product.
    narrative: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost: Option<crate::domain::cost::CostReport>,
}

/// The report's display-ready value for one recorded telemetry field. The raw
/// statistics remain available, but cumulative counters expose `delta` as the
/// useful headline figure rather than their meaningless range mean.
#[derive(Serialize)]
struct ReportField {
    classification: ReportFieldClassification,
    unit: &'static str,
    delta: Option<f64>,
    #[serde(flatten)]
    stats: FieldStats,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ReportFieldClassification {
    Cumulative,
    Instantaneous,
}

#[derive(Clone, Copy)]
struct ReportFieldDefinition {
    unit: &'static str,
    classification: ReportFieldClassification,
}

// These are the exact field names written by the normalised telemetry path.
// Energy values remain source-defined extras, so the report includes the
// common FoxESS cumulative fields without converting or inventing totals.
const REPORT_FIELDS: &[&str] = &[
    "generation",
    "generationToday",
    "pv_power_w",
    "inverter_power_w",
    "battery_power_w",
    "battery_soc_pct",
    "cell_mv_min",
    "cell_mv_max",
    "temp_min_c",
    "temp_max_c",
];

async fn plant_report(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(history): State<History>,
    State(narrator): State<Narration>,
    State(svc): State<Svc>,
    State(events): State<FlexEvents>,
    Query(query): Query<ReportQuery>,
) -> Result<Response, (StatusCode, String)> {
    require_read(&ctx, &id).map_err(|code| (code, "not found".to_owned()))?;
    validate_history_id(&id)?;
    let Some(history) = history else {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "history store is not configured".into(),
        ));
    };
    let (from_ms, to_ms) = history_window(query.from_ms, query.to_ms)?;
    let mut report = build_report(history.as_ref(), &id, from_ms, to_ms)
        .await
        .map_err(history_error)?;
    let slots = history.energy_slots(&id, from_ms, to_ms).await.map_err(history_error)?;
    if !slots.is_empty() {
        let cfg = svc.snapshot();
        let site = cfg.sites.iter().find(|s| s.id == id);
        let rates = history.tariff_rates(&id).await.map_err(history_error)?;
        let tariffs_connected = site.is_some_and(|site| site.octopus.is_some()) || events.has_tariffs(&id);
        report.cost = crate::domain::cost::aggregate(
            &slots, &rates, site.and_then(|site| site.tariff.as_ref()),
            tariffs_connected, from_ms, to_ms, now_ms(),
        );
    }
    if query.narrative {
        report.narrative = narrate_report(narrator.as_deref(), &report, &svc).await;
    }
    match query.format.as_deref() {
        None | Some("") | Some("json") => Ok(Json(report).into_response()),
        Some("csv") => csv_report_response(&report),
        Some(format) => Err((
            StatusCode::BAD_REQUEST,
            format!("unsupported report format {format:?}"),
        )),
    }
}

/// Ask the narrator for a plain-language summary. Every failure path — no
/// narrator configured, unreachable host, bad response — degrades to `None`
/// and logs, because the statistics are the deliverable and a missing summary
/// must never turn a good report into an error.
async fn narrate_report(
    narrator: Option<&dyn Narrator>,
    report: &PlantReport,
    svc: &Svc,
) -> Option<String> {
    let narrator = narrator?;
    // A partial tariff cannot support a cost narrative. Only an absent
    // ledger uses the cost narrative formatter with the same date-free input.
    if report.cost.as_ref().is_some_and(|c| crate::domain::cost_prompt::cost_prompt(c, "").is_none()) { return None; }
    match narrator.narrate(&report_prompt(report, svc)).await {
        Ok(narrative) => Some(narrative),
        Err(error) => {
            tracing::warn!("narrative unavailable for {}: {error}", report.plant);
            None
        }
    }
}

/// Keep recorded readings together and put missing fields in one final line.
/// Site metadata is prompt-only; the report's JSON and CSV remain unchanged.
fn report_prompt(report: &PlantReport, svc: &Svc) -> String {
    let cfg = svc.snapshot();
    let name = cfg
        .sites
        .iter()
        .find(|site| site.id == report.plant)
        .map(|site| site.name.as_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&report.plant);
    if let Some(prompt) = report.cost.as_ref().and_then(|cost| crate::domain::cost_prompt::cost_prompt(cost,name)) {
        return prompt;
    }
    let timezone = site_timezone(svc, &report.plant);
    let tz = timezone
        .parse::<chrono_tz::Tz>()
        .unwrap_or(chrono_tz::Europe::London);
    let timezone_label = if tz == chrono_tz::Europe::London {
        "UK time"
    } else {
        tz.name()
    };
    let mut lines = vec![format!(
        "You write a short factual summary of a home solar and battery system's report for its owner.\n\
         Rules: use only the figures listed under 'Recorded'. Never describe a recorded figure as missing. \
         Do not estimate, compare with other periods, or give advice. \
         Write 3 short sentences in plain British English, no headings or lists.\n\n\
         Site: {name}\nPeriod: {} to {} ({timezone_label})\n\nRecorded:",
        report_timestamp(report.from_ms, tz),
        report_timestamp(report.to_ms, tz),
    )];
    let mut missing = Vec::new();
    for (field, stats) in &report.stats {
        let label = report_field_label(field);
        if stats.stats.count == 0 {
            missing.push(label.to_lowercase());
            continue;
        }
        if stats.classification == ReportFieldClassification::Cumulative {
            let total = match stats.delta {
                Some(delta) => format!("{} over the period", report_number(delta, stats.unit)),
                None => "total unavailable (counter could not be verified)".into(),
            };
            lines.push(format!("- {label}: {total}"));
            continue;
        }
        let parts = [
            ("min", stats.stats.min),
            ("max", stats.stats.max),
            ("mean", stats.stats.mean),
            ("last", stats.stats.last),
        ]
        .into_iter()
        .filter_map(|(kind, value)| {
            value.map(|value| format!("{kind} {}", report_number(value, stats.unit)))
        })
        .collect::<Vec<_>>();
        lines.push(format!("- {label}: {}", parts.join(", ")));
    }
    let alerts = report
        .alert_counts
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|(severity, count)| format!("{count} {severity}"))
        .collect::<Vec<_>>();
    lines.push(format!(
        "- Alerts: {}",
        if alerts.is_empty() {
            "none".into()
        } else {
            alerts.join(", ")
        }
    ));
    if !missing.is_empty() {
        lines.push(format!(
            "\nNot recorded by this system: {}.",
            missing.join(", ")
        ));
    }
    lines.join("\n")
}

fn report_field_label(field: &str) -> String {
    match field {
        "generation" => "Energy generated",
        "generationToday" => "Energy generated today",
        "pv_power_w" => "Solar power",
        // FoxESS generationPower is copied with its sign intact; the backend
        // does not define the direction, so do not invent a sign convention.
        "inverter_power_w" => "Inverter power",
        "battery_power_w" => "Battery power",
        "battery_soc_pct" => "Battery state of charge",
        "cell_mv_min" => "Lowest cell voltage",
        "cell_mv_max" => "Highest cell voltage",
        "temp_min_c" => "Lowest battery temperature",
        "temp_max_c" => "Highest battery temperature",
        _ => return field.replace('_', " "),
    }
    .into()
}

fn report_number(value: f64, unit: &str) -> String {
    match unit {
        "W" if value.abs() >= 1000.0 => format!("{:.1} kW", value / 1000.0),
        "W" => format!("{value:.0} W"),
        "%" | "kWh" => format!("{value:.1} {unit}"),
        _ => {
            let rounded = format!("{value:.2}");
            format!(
                "{} {unit}",
                rounded.trim_end_matches('0').trim_end_matches('.')
            )
        }
    }
}

/// Field meaning lives beside units so new report fields cannot accidentally
/// receive cumulative-counter treatment just because their unit is kWh.
fn report_field_definition(field: &str) -> ReportFieldDefinition {
    match field {
        "generation" | "generationToday" => ReportFieldDefinition {
            unit: "kWh",
            classification: ReportFieldClassification::Cumulative,
        },
        "pv_power_w" | "inverter_power_w" | "battery_power_w" => ReportFieldDefinition {
            unit: "W",
            classification: ReportFieldClassification::Instantaneous,
        },
        "battery_soc_pct" => ReportFieldDefinition {
            unit: "%",
            classification: ReportFieldClassification::Instantaneous,
        },
        "cell_mv_min" | "cell_mv_max" => ReportFieldDefinition {
            unit: "mV",
            classification: ReportFieldClassification::Instantaneous,
        },
        "temp_min_c" | "temp_max_c" => ReportFieldDefinition {
            unit: "°C",
            classification: ReportFieldClassification::Instantaneous,
        },
        _ => ReportFieldDefinition {
            unit: "units",
            classification: ReportFieldClassification::Instantaneous,
        },
    }
}

fn report_timestamp(timestamp_ms: i64, timezone: chrono_tz::Tz) -> String {
    chrono::DateTime::from_timestamp_millis(timestamp_ms)
        .map(|timestamp| {
            timestamp
                .with_timezone(&timezone)
                .format("%-d %b %Y %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| format!("{timestamp_ms} ms since the Unix epoch"))
}

/// A counter's range is only meaningful when every recorded value moves
/// forwards. Requiring every statistics sample to have a matching ordered
/// history point deliberately fails safe if history is incomplete or a reset
/// occurred; a plausible-looking total would be worse than no total.
fn cumulative_delta(stats: &FieldStats, points: &[SeriesPoint], field_index: usize) -> Option<f64> {
    if stats.count == 0 {
        return None;
    }
    let min = stats.min.filter(|value| value.is_finite())?;
    let max = stats.max.filter(|value| value.is_finite())?;
    if max < min {
        return None;
    }

    let mut previous = None;
    let mut samples = 0_u64;
    for point in points {
        let value = point.v.get(field_index).copied().flatten()?;
        if !value.is_finite() || previous.is_some_and(|earlier| value < earlier) {
            return None;
        }
        previous = Some(value);
        samples += 1;
    }
    (samples == stats.count && samples >= 2).then_some(max - min)
}

async fn build_report(
    history: &dyn HistoryStore,
    site: &str,
    from_ms: i64,
    to_ms: i64,
) -> Result<PlantReport, String> {
    let requested = REPORT_FIELDS.iter().map(|field| async move {
        history
            .stats(site, None, field, from_ms, to_ms)
            .await
            .map(|stats| ((*field).to_owned(), stats))
    });
    let raw_stats: BTreeMap<_, _> = futures_util::future::try_join_all(requested)
        .await?
        .into_iter()
        .collect();
    let cumulative_fields: Vec<_> = REPORT_FIELDS
        .iter()
        .copied()
        .filter(|field| {
            report_field_definition(field).classification == ReportFieldClassification::Cumulative
        })
        .collect();
    let cumulative_points = history
        .series(SeriesQuery {
            site: site.to_owned(),
            battery: None,
            fields: cumulative_fields
                .iter()
                .map(|field| (*field).to_owned())
                .collect(),
            from_ms,
            to_ms,
            // This is intentionally the finest HistoryStore bucket. A coarser
            // average could conceal a reset inside its bucket.
            window_s: 1,
        })
        .await?;
    let stats = raw_stats
        .into_iter()
        .map(|(field, stats)| {
            let definition = report_field_definition(&field);
            let delta = (definition.classification == ReportFieldClassification::Cumulative)
                .then(|| {
                    let index = cumulative_fields
                        .iter()
                        .position(|candidate| *candidate == field)
                        .expect("cumulative report field must be requested");
                    cumulative_delta(&stats, &cumulative_points, index)
                })
                .flatten();
            (
                field,
                ReportField {
                    classification: definition.classification,
                    unit: definition.unit,
                    delta,
                    stats,
                },
            )
        })
        .collect();
    let alerts = history.alert_history(Some(site), from_ms, to_ms).await?;
    let mut alert_counts = BTreeMap::from([
        ("fault".to_owned(), 0),
        ("info".to_owned(), 0),
        ("warning".to_owned(), 0),
    ]);
    // alert_history contains raise and clear transitions. A report counts
    // incidents raised in the window, not their later clear transitions.
    for alert in alerts.into_iter().filter(|alert| alert.active) {
        *alert_counts.entry(alert.severity).or_default() += 1;
    }
    Ok(PlantReport {
        plant: site.to_owned(),
        from_ms,
        to_ms,
        stats,
        alert_counts,
        narrative: None, cost: None,
    })
}

fn csv_report_response(report: &PlantReport) -> Result<Response, (StatusCode, String)> {
    let body = report_csv(report);
    let filename = format!(
        "report-{}-{}-{}.csv",
        safe_filename_part(&report.plant),
        report.from_ms,
        report.to_ms
    );
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        body,
    )
        .into_response())
}

fn report_csv(report: &PlantReport) -> String {
    let mut out = String::new();
    push_csv_row(
        &mut out,
        [
            "plant",
            "from_ms",
            "to_ms",
            "section",
            "field",
            "classification",
            "delta",
            "min",
            "max",
            "mean",
            "last",
            "count",
        ],
    );
    for (field, stats) in &report.stats {
        push_csv_row(
            &mut out,
            [
                report.plant.clone(),
                report.from_ms.to_string(),
                report.to_ms.to_string(),
                "stats".into(),
                field.clone(),
                match stats.classification {
                    ReportFieldClassification::Cumulative => "cumulative".into(),
                    ReportFieldClassification::Instantaneous => "instantaneous".into(),
                },
                optional_number(stats.delta),
                if stats.classification == ReportFieldClassification::Instantaneous {
                    optional_number(stats.stats.min)
                } else {
                    String::new()
                },
                if stats.classification == ReportFieldClassification::Instantaneous {
                    optional_number(stats.stats.max)
                } else {
                    String::new()
                },
                if stats.classification == ReportFieldClassification::Instantaneous {
                    optional_number(stats.stats.mean)
                } else {
                    String::new()
                },
                if stats.classification == ReportFieldClassification::Instantaneous {
                    optional_number(stats.stats.last)
                } else {
                    String::new()
                },
                if stats.stats.count == 0 {
                    String::new()
                } else {
                    stats.stats.count.to_string()
                },
            ],
        );
    }
    for (severity, count) in &report.alert_counts {
        push_csv_row(
            &mut out,
            [
                report.plant.clone(),
                report.from_ms.to_string(),
                report.to_ms.to_string(),
                "alerts".into(),
                severity.clone(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                count.to_string(),
            ],
        );
    }
    if let Some(cost) = &report.cost {
        out.push('\n');
        push_csv_row(&mut out,["Cost performance","value"]);
        if let Ok(serde_json::Value::Object(fields)) = serde_json::to_value(cost) {
            for (field,value) in fields {
                push_csv_row(&mut out,[field,match value { serde_json::Value::String(s)=>s,other=>other.to_string() }]);
            }
        }
    }
    out
}

fn optional_number(value: Option<f64>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

fn push_csv_row<I, S>(out: &mut String, cells: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    for (index, cell) in cells.into_iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        let cell = cell.as_ref();
        if cell.contains([',', '"', '\r', '\n']) {
            out.push('"');
            out.push_str(&cell.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(cell);
        }
    }
    out.push('\n');
}

fn safe_filename_part(value: &str) -> String {
    let value = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if value.is_empty() {
        "site".into()
    } else {
        value
    }
}

/// An inverted range is a caller mistake, not an empty result: Influx would
/// return nothing and the response would read as "no data recorded".
fn history_window(
    from_ms: Option<i64>,
    to_ms: Option<i64>,
) -> Result<(i64, i64), (StatusCode, String)> {
    let to_ms = to_ms.unwrap_or_else(now_ms);
    let from_ms = from_ms.unwrap_or_else(|| to_ms.saturating_sub(DAY_MS));
    if from_ms > to_ms {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("from_ms ({from_ms}) is after to_ms ({to_ms})"),
        ));
    }
    Ok((from_ms, to_ms))
}

fn history_error(error: String) -> (StatusCode, String) {
    (StatusCode::SERVICE_UNAVAILABLE, error)
}

#[derive(Default, Deserialize)]
struct AlertQuery {
    site: Option<String>,
    severity: Option<String>,
    active: Option<bool>,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
}

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

fn validate_history_id(id: &str) -> Result<(), (StatusCode, String)> {
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')) {
        return Err((StatusCode::BAD_REQUEST, "site and battery ids must be 1-64 ASCII letters, digits, underscores, hyphens or dots".into()));
    }
    Ok(())
}

async fn list_alerts(
    Extension(ctx): Extension<auth::AuthContext>,
    State(history): State<History>,
    Query(query): Query<AlertQuery>,
) -> Result<Json<Vec<Alert>>, (StatusCode, String)> {
    if let Some(site) = query.site.as_deref() {
        require_read(&ctx, site).map_err(|code| (code, "not found".to_owned()))?;
        validate_history_id(site)?;
    }
    let Some(history) = history else {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            "alert history is not enabled for this server".into(),
        ));
    };
    let (from_ms, to_ms) = history_window(query.from_ms, query.to_ms)?;
    let mut records = history
        .alert_history(query.site.as_deref(), from_ms, to_ms)
        .await
        .map_err(|error| (StatusCode::SERVICE_UNAVAILABLE, error))?;
    records.retain(|record| {
        query
            .severity
            .as_deref()
            .is_none_or(|severity| record.severity == severity)
            && query.active.is_none_or(|active| record.active == active)
    });
    records.retain(|r| ctx.visible_site(&r.site));
    Ok(Json(records.into_iter().map(alert_from_record).collect()))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn alert_from_record(record: AlertRecord) -> Alert {
    Alert {
        id: format!(
            "{}:{}:{}:{}:{}",
            record.site, record.device, record.code, record.ts_ms, record.active
        ),
        plant: record.site,
        device_sn: record.device,
        severity: record.severity,
        code: record.code,
        message: record.message,
        recorded_at: u64::try_from(record.ts_ms).unwrap_or(0) / 1_000,
        active: record.active,
    }
}

// --- write handlers (live: persist + hot-reload) ----------------------------

/// New-plant body. Inverters are optional — include one with a data source to
/// watch its poll task spawn with no restart.
#[derive(Deserialize)]
struct PlantInput {
    id: String,
    name: String,
    #[serde(default)]
    meta: SiteMeta,
    #[serde(default)]
    inverters: Vec<Inverter>,
}

#[derive(Deserialize)]
struct PlantUpdate {
    name: String,
    #[serde(default)]
    meta: SiteMeta,
}

async fn create_plant(
    Extension(ctx): Extension<auth::AuthContext>,
    State(svc): State<Svc>,
    Json(input): Json<PlantInput>,
) -> Result<(StatusCode, Json<Plant>), (StatusCode, String)> {
    require_admin(&ctx).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    let mut cfg = svc.snapshot();
    validate_inverter_sources(&input.inverters)?;
    for inverter in &input.inverters {
        for source in inverter.source.iter().chain(inverter.batteries.iter().map(|b| &b.source)) {
            super::registry::TelemetrySourceFactory::validate_plugin(source, &cfg.models)
                .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
        }
    }
    if cfg.sites.iter().any(|s| s.id == input.id) {
        return Err((
            StatusCode::CONFLICT,
            format!("plant {:?} already exists", input.id),
        ));
    }
    let site = Site {
        id: input.id,
        name: input.name,
        inverters: input.inverters,
        meta: input.meta,
        alert_rules: vec![],
        peripherals: vec![],
        vpp: None,
        octopus: None, energy_provider: None, tariff: None,
    };
    let plant = build_plant(&site);
    cfg.sites.push(site);
    svc.commit_sites(cfg.sites).map_err(|e| {
        tracing::error!("commit: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, e)
    })?;
    Ok((StatusCode::CREATED, Json(plant)))
}

fn validate_inverter_sources(inverters: &[Inverter]) -> Result<(), (StatusCode, String)> {
    if let Some(inverter) = inverters.iter().find(|inverter| inverter.source.is_none()) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("inverter {:?} must include a source", inverter.id),
        ));
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OctopusPolicyInput {
    auto_join: bool,
    dry_run: bool,
}

async fn put_octopus_policy(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(runtime): State<Arc<IntegrationRuntime>>,
    input: Result<Json<OctopusPolicyInput>, JsonRejection>,
) -> Result<Json<OctopusPolicyInput>, (StatusCode, String)> {
    require_write(&ctx, &id).map_err(|code| (code, "insufficient access".into()))?;
    shadow_write_forbidden(&svc)?;
    let Json(input) = input.map_err(|_| (StatusCode::BAD_REQUEST, "Expected auto_join and dry_run booleans only".into()))?;
    let _guard = runtime.edits.lock().await;
    let mut cfg = svc.snapshot();
    let site = cfg.sites.iter_mut().find(|site| site.id == id)
        .ok_or((StatusCode::NOT_FOUND, "not found".into()))?;
    let policy = site.octopus.as_mut()
        .ok_or((StatusCode::NOT_FOUND, "Octopus not configured".into()))?;
    let (old_auto_join, old_dry_run) = (policy.auto_join, policy.dry_run);
    policy.auto_join = input.auto_join;
    policy.dry_run = input.dry_run;
    svc.commit_sites(cfg.sites).map_err(|error| {
        tracing::error!(%error, "Octopus policy commit failed");
        (StatusCode::INTERNAL_SERVER_ERROR, "Could not save policy".into())
    })?;
    tracing::info!(site = %id, caller = ?ctx.identity.as_deref().unwrap_or(match ctx.ingress {
        auth::Ingress::Loopback => "loopback", auth::Ingress::AdminNetwork => "admin_network", auth::Ingress::Other => "other",
    }), auto_join = %format_args!("{old_auto_join}→{}", input.auto_join),
        dry_run = %format_args!("{old_dry_run}→{}", input.dry_run), "Octopus policy updated");
    Ok(Json(input))
}

async fn update_plant(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    Json(input): Json<PlantUpdate>,
) -> Result<Json<Plant>, StatusCode> {
    require_admin(&ctx)?;
    if svc.is_shadow() { return Err(StatusCode::FORBIDDEN); }
    let mut cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    site.name = input.name;
    site.meta = input.meta;
    let plant = build_plant(site);
    svc.commit_sites(cfg.sites).map_err(|e| {
        tracing::error!("commit: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(Json(plant))
}

async fn delete_plant(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
) -> Result<StatusCode, StatusCode> {
    require_admin(&ctx)?;
    if svc.is_shadow() { return Err(StatusCode::FORBIDDEN); }
    let mut cfg = svc.snapshot();
    let before = cfg.sites.len();
    cfg.sites.retain(|s| s.id != id);
    if cfg.sites.len() == before {
        return Err(StatusCode::NOT_FOUND);
    }
    svc.commit_sites(cfg.sites).map_err(|e| {
        tracing::error!("commit: {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(StatusCode::NO_CONTENT)
}

// --- alert rules -----------------

async fn get_alert_rules(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
) -> Result<Json<Vec<AlertRule>>, StatusCode> {
    require_write(&ctx, &id)?;
    let cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter()
        .find(|s| s.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(site.alert_rules.clone()))
}

/// Replace a site's alert rules wholesale. Validates every channel (WhatsApp
/// numbers must be E.164) before persisting; delivery itself is stubbed.
async fn put_alert_rules(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    Json(rules): Json<Vec<AlertRule>>,
) -> Result<Json<Vec<AlertRule>>, (StatusCode, String)> {
    require_admin(&ctx).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    for rule in &rules {
        for ch in &rule.channels {
            ch.validate().map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        }
    }
    let mut cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or((StatusCode::NOT_FOUND, format!("no plant {id:?}")))?;
    site.alert_rules = rules.clone();
    svc.commit_sites(cfg.sites).map_err(|e| {
        tracing::error!("commit: {e}");
        (StatusCode::INTERNAL_SERVER_ERROR, e)
    })?;
    Ok(Json(rules))
}

// --- per-site FoxESS + Axle VPP settings ---------------------------

/// Return one site's VPP mapping/policy with both credential references masked.
/// The body is `null` when the site has not opted in yet.
async fn get_vpp(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
) -> Result<Json<Option<VppSettings>>, StatusCode> {
    require_read(&ctx, &id)?;
    let cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter()
        .find(|s| s.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(site.vpp.clone().map(redact_vpp)))
}

/// Replace a site's VPP settings. `null` disables the integration. A masked
/// key (`"***"`) preserves the existing environment reference, ensuring the
/// browser never receives a usable credential value.
async fn put_vpp(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    Json(mut input): Json<Option<VppSettings>>,
) -> Result<Json<Option<VppSettings>>, (StatusCode, String)> {
    require_admin(&ctx).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    let mut cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or((StatusCode::NOT_FOUND, format!("no plant {id:?}")))?;
    if let Some(settings) = input.as_mut() {
        if let Some(current) = &site.vpp {
            keep_vpp_keys_if_redacted(settings, current);
        }
        settings
            .validate()
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    }
    site.vpp = input.clone();
    svc.commit_sites(cfg.sites)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(input.map(redact_vpp)))
}

// --- device models --------------------------------------------------

/// All decoding model maps (`registers` for Modbus, `topics` for MQTT). No
/// secrets live here — broker creds are on the inverter source, not the model.
async fn list_models(
    Extension(ctx): Extension<auth::AuthContext>,
    State(svc): State<Svc>,
) -> Result<Json<BTreeMap<String, ModelMap>>, StatusCode> {
    require_admin(&ctx)?;
    Ok(Json(svc.snapshot().models))
}

/// Create or replace one model map by name. Restarts any inverter that decodes
/// through it (its signature changes).
async fn upsert_model(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(name): Path<String>,
    State(svc): State<Svc>,
    Json(model): Json<ModelMap>,
) -> Result<StatusCode, (StatusCode, String)> {
    require_admin(&ctx).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    let mut cfg = svc.snapshot();
    let created = !cfg.models.contains_key(&name);
    cfg.models.insert(name, model);
    svc.commit_models(cfg.models)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    })
}

async fn delete_model(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(name): Path<String>,
    State(svc): State<Svc>,
) -> Result<StatusCode, (StatusCode, String)> {
    require_admin(&ctx).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    let mut cfg = svc.snapshot();
    if cfg.models.remove(&name).is_none() {
        return Err((StatusCode::NOT_FOUND, format!("no model {name:?}")));
    }
    svc.commit_models(cfg.models)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(StatusCode::NO_CONTENT)
}

// --- per-inverter data source ---------------------------------------

/// Sentinel returned for a present password and accepted on write to mean
/// "keep the stored value" — so secrets are never sent to the browser.
const REDACTED: &str = "***";

fn redact_vpp(mut settings: VppSettings) -> VppSettings {
    settings.foxess_api_key = REDACTED.to_string();
    settings.axle_api_key = REDACTED.to_string();
    settings
}

fn keep_vpp_keys_if_redacted(incoming: &mut VppSettings, current: &VppSettings) {
    if incoming.foxess_api_key == REDACTED {
        incoming.foxess_api_key.clone_from(&current.foxess_api_key);
    }
    if incoming.axle_api_key == REDACTED {
        incoming.axle_api_key.clone_from(&current.axle_api_key);
    }
}

/// Return one inverter's data source with its MQTT password redacted.
async fn get_source(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
) -> Result<Json<Option<DataSource>>, StatusCode> {
    require_admin(&ctx)?;
    let cfg = svc.snapshot();
    let inv = cfg
        .sites
        .iter()
        .flat_map(|s| &s.inverters)
        .find(|i| i.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(inv.source.clone().map(redact)))
}

/// Replace one inverter's data source. A redacted (`"***"`) or omitted MQTT
/// password preserves the currently-stored value, so an edit that doesn't touch
/// the password never overwrites it with the mask.
async fn put_source(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    Json(mut source): Json<DataSource>,
) -> Result<Json<DataSource>, (StatusCode, String)> {
    require_admin(&ctx).map_err(|code| (code, "insufficient role".to_owned()))?;
    shadow_write_forbidden(&svc)?;
    let mut cfg = svc.snapshot();
    let Some(inv) = cfg
        .sites
        .iter_mut()
        .flat_map(|s| &mut s.inverters)
        .find(|i| i.id == id)
    else {
        return Err((StatusCode::NOT_FOUND, format!("no inverter {id:?}")));
    };
    if let Some(cur) = &inv.source {
        keep_password_if_redacted(&mut source, cur);
    }
    super::registry::TelemetrySourceFactory::validate_plugin(&source, &cfg.models)
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    inv.source = Some(source.clone());
    svc.commit_sites(cfg.sites)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(redact(source)))
}

/// Replace any present MQTT password with the redaction sentinel.
fn redact(src: DataSource) -> DataSource {
    match src {
        DataSource::Mqtt {
            host,
            port,
            base_topic,
            map,
            stale_after_secs,
            username,
            password,
        } => DataSource::Mqtt {
            host,
            port,
            base_topic,
            map,
            stale_after_secs,
            username,
            password: password.map(|_| REDACTED.to_string()),
        },
        DataSource::FoxessCloud {
            device_sn, poll_ms, pv_source, ..
        } => DataSource::FoxessCloud {
            device_sn,
            api_key: REDACTED.to_string(),
            poll_ms,
            pv_source,
        },
        other => other,
    }
}

/// If the incoming MQTT password is the redaction sentinel (or absent), restore
/// the previously-stored password so a metadata-only edit keeps the secret ref.
fn keep_password_if_redacted(incoming: &mut DataSource, current: &DataSource) {
    match (incoming, current) {
        (
            DataSource::Mqtt {
                password: new_pw, ..
            },
            DataSource::Mqtt {
                password: cur_pw, ..
            },
        ) => {
            if new_pw.as_deref() == Some(REDACTED) || new_pw.is_none() {
                *new_pw = cur_pw.clone();
            }
        }
        (
            DataSource::FoxessCloud {
                api_key: new_key, ..
            },
            DataSource::FoxessCloud {
                api_key: old_key, ..
            },
        ) if new_key == REDACTED => new_key.clone_from(old_key),
        _ => {}
    }
}

fn build_plant(s: &Site) -> Plant {
    let invs = s.inverters.len();
    Plant {
        id: s.id.clone(),
        name: s.name.clone(),
        status: None,
        country: s.meta.country.clone(),
        city: s.meta.city.clone(),
        commissioned: s.meta.commissioned.clone(),
        system_size_kwp: (s.meta.system_size_kwp > 0.0).then_some(s.meta.system_size_kwp),
        today_yield_kwh: None,
        total_yield_kwh: None,
        inverter_count: invs,
    }
}

/// Map one inverter and its real batteries to `Device` rows. `site` is the
/// owning site id, or `None` for an orphan (→ empty `plant`, `assigned = false`).
/// Live values (SoC, charge/discharge) arrive over WS. The REST inventory does
/// not invent a connection or grid state before a live reading has arrived.
fn inverter_devices(inv: &Inverter, site: Option<&str>) -> Vec<Device> {
    let Some(source) = &inv.source else {
        return vec![];
    };
    let plant = site.unwrap_or("").to_string();
    let assigned = site.is_some();
    let mut out = vec![Device {
        id: inv.id.clone(),
        plant: plant.clone(),
        name: inv.name.clone(),
        sn: source_device_sn(source),
        category: "Inverter".into(),
        soc_pct: None,
        communication: "unknown".into(),
        grid: None,
        status: "Unknown".into(),
        assigned,
        parent_inverter: None,
        control_supported: Some(SchedulerControlFactory::supports(inv)),
    }];
    for b in &inv.batteries {
        out.push(Device {
            id: b.id.clone(),
            plant: plant.clone(),
            name: b.name.clone(),
            sn: source_device_sn(&b.source),
            category: "Battery".into(),
            soc_pct: None, // live SoC arrives via WS, not REST
            communication: "unknown".into(),
            grid: None,
            status: "Unknown".into(),
            assigned,
            parent_inverter: Some(inv.id.clone()),
            control_supported: None,
        });
    }
    out
}

fn build_devices(s: &Site) -> Vec<Device> {
    // Real inverters + their real batteries from config.
    s.inverters
        .iter()
        .flat_map(|inv| inverter_devices(inv, Some(&s.id)))
        .collect()
}

fn source_device_sn(source: &DataSource) -> String {
    match source {
        DataSource::FoxessCloud { device_sn, .. } => device_sn.clone(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    include!("http_security_tests.rs");
    include!("octopus_policy_tests.rs");
    include!("octopus_integration_tests.rs");
    include!("cost_report_tests.rs");
    use super::*;
    use crate::ports::{
        AppConfig, FieldStats, FlexAuditRecord, HistPoint, SeriesPoint, SeriesQuery, ServerCfg,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[test]
    fn admin_guards_allow_every_site() {
        let ctx = auth::decide(auth::Ingress::AdminNetwork, None);
        assert_eq!(require_admin(&ctx), Ok(()));
        for site in ["site-c", "elsewhere", ""] {
            assert_eq!(require_read(&ctx, site), Ok(()));
            assert_eq!(require_write(&ctx, site), Ok(()));
        }
    }

    #[test]
    fn owner_guards_hide_sites_outside_its_scope() {
        let ctx = auth::decide(auth::Ingress::Loopback, Some((
            "owner@example.com".into(), auth::Role::SiteOwner,
            auth::Scope::Sites(vec!["site-c".into()]),
        )));
        assert!(!ctx.is_fleet_wide());
        assert_eq!(require_admin(&ctx), Err(StatusCode::FORBIDDEN));
        assert_eq!(require_read(&ctx, "site-c"), Ok(()));
        assert_eq!(require_write(&ctx, "site-c"), Ok(()));
        for site in ["elsewhere", ""] {
            assert_eq!(require_read(&ctx, site), Err(StatusCode::NOT_FOUND));
            assert_eq!(require_write(&ctx, site), Err(StatusCode::NOT_FOUND));
        }
    }

    #[test]
    fn fleet_reader_guards_forbid_writes_to_visible_sites() {
        let ctx = auth::decide(auth::Ingress::Other, None);
        assert_eq!(require_admin(&ctx), Err(StatusCode::FORBIDDEN));
        for site in ["site-c", "elsewhere", ""] {
            assert_eq!(require_read(&ctx, site), Ok(()));
            assert_eq!(require_write(&ctx, site), Err(StatusCode::FORBIDDEN));
        }
    }

    #[test]
    fn denied_guards_hide_every_site() {
        let ctx = auth::decide(auth::Ingress::Loopback, None);
        assert_eq!(require_admin(&ctx), Err(StatusCode::FORBIDDEN));
        for site in ["site-c", "elsewhere", ""] {
            assert_eq!(require_read(&ctx, site), Err(StatusCode::NOT_FOUND));
            assert_eq!(require_write(&ctx, site), Err(StatusCode::NOT_FOUND));
        }
    }

    struct TestConfigService {
        config: Mutex<AppConfig>,
        shadow: bool,
    }

    struct TestFlexEventReader {
        result: Result<Vec<crate::domain::FlexEvent>, String>,
    }

    #[tokio::test]
    async fn octopus_credits_are_site_scoped_and_read_permissions_still_apply() {
        struct CreditsReader;
        impl FlexEventReader for CreditsReader {
            fn events_for_site(&self, _: &str) -> Result<Vec<crate::domain::FlexEvent>, String> { Ok(vec![]) }
            fn credits_for_site(&self, site: &str) -> Option<crate::ports::OctopusCredits> {
                Some(crate::ports::OctopusCredits {
                    token_balance: if site == "site-a" { 2 } else { 1 },
                    updated_at_ms: 1_794_582_000_000,
                })
            }
        }
        let svc = service();
        let mut a = site(vec![]);
        a.id = "site-a".into();
        a.octopus = Some(crate::domain::OctopusSiteCfg::default());
        let mut b = a.clone();
        b.id = "site-b".into();
        svc.commit_sites(vec![a, b]).unwrap();
        let reader: FlexEvents = Arc::new(CreditsReader);
        for (id, balance) in [("site-a", 2), ("site-b", 1)] {
            let Json(response) = get_octopus_events(
                Extension(auth::decide(auth::Ingress::Other, None)), Path(id.into()),
                State(svc.clone()), State(reader.clone()),
            ).await.unwrap();
            assert_eq!(response.credits.unwrap().token_balance, balance);
            assert_eq!(response.timezone, "Europe/London");
        }
        let owner = auth::decide(auth::Ingress::Loopback, Some((
            "owner@example.invalid".into(), auth::Role::SiteOwner,
            auth::Scope::Sites(vec!["site-a".into()]),
        )));
        let denied = get_octopus_events(
            Extension(owner), Path("site-b".into()), State(svc.clone()), State(reader.clone()),
        ).await.unwrap_err();
        assert_eq!(denied.0, StatusCode::NOT_FOUND);
        let denied = get_octopus_events(
            Extension(auth::decide(auth::Ingress::Loopback, None)), Path("site-a".into()),
            State(svc), State(reader),
        ).await.unwrap_err();
        assert_eq!(denied.0, StatusCode::NOT_FOUND);
    }

    impl FlexEventReader for TestFlexEventReader {
        fn events_for_site(&self, _site: &str) -> Result<Vec<crate::domain::FlexEvent>, String> {
            self.result.clone()
        }
    }

    struct TestAxleEventSource {
        result: Result<Vec<AxleEvent>, String>,
    }

    #[async_trait::async_trait]
    impl crate::ports::AxleEventSource for TestAxleEventSource {
        async fn events(&self) -> Result<Vec<AxleEvent>, String> {
            self.result.clone()
        }
    }

    struct TestAxleEventSourceFactory {
        result: Result<Vec<AxleEvent>, String>,
    }

    impl AxleEventSourceFactory for TestAxleEventSourceFactory {
        fn source(
            &self,
            _resolved_api_key: String,
        ) -> Result<Arc<dyn crate::ports::AxleEventSource>, String> {
            Ok(Arc::new(TestAxleEventSource {
                result: self.result.clone(),
            }))
        }
    }

    fn report_field(field: &str, stats: FieldStats, delta: Option<f64>) -> ReportField {
        let definition = report_field_definition(field);
        ReportField {
            classification: definition.classification,
            unit: definition.unit,
            delta,
            stats,
        }
    }

    struct TestHistoryStore {
        series: Vec<SeriesPoint>,
        stats: BTreeMap<String, FieldStats>,
        records: Vec<AlertRecord>,
        error: Option<String>,
        requested: Mutex<Vec<(Option<String>, i64, i64)>>,
    }

    #[derive(Default)]
    struct TestAuditStore {
        audits: Mutex<Vec<FlexAuditRecord>>,
    }

    #[async_trait::async_trait]
    impl HistoryStore for TestHistoryStore {
        fn record(&self, _point: HistPoint) {}

        fn record_alert(&self, _alert: AlertRecord) {}

        fn record_flex_audit(&self, _audit: FlexAuditRecord) {}

        async fn series(&self, _query: SeriesQuery) -> Result<Vec<SeriesPoint>, String> {
            match &self.error {
                Some(error) => Err(error.clone()),
                None => Ok(self.series.clone()),
            }
        }

        async fn stats(
            &self,
            _site: &str,
            _battery: Option<&str>,
            _field: &str,
            _from_ms: i64,
            _to_ms: i64,
        ) -> Result<FieldStats, String> {
            match &self.error {
                Some(error) => Err(error.clone()),
                None => Ok(self.stats.get(_field).cloned().unwrap_or_default()),
            }
        }

        async fn alert_history(
            &self,
            site: Option<&str>,
            from_ms: i64,
            to_ms: i64,
        ) -> Result<Vec<AlertRecord>, String> {
            self.requested
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((site.map(str::to_owned), from_ms, to_ms));
            match &self.error {
                Some(error) => Err(error.clone()),
                None => Ok(self.records.clone()),
            }
        }

        async fn daily_counter_totals(
            &self,
            _site: &str,
            _from_ms: i64,
            _to_ms: i64,
            fields: &[&str],
        ) -> Result<BTreeMap<String, f64>, String> {
            if let Some(error) = &self.error {
                return Err(error.clone());
            }
            // Derive each field's delta from the canned stats' spread (max−min),
            // so a test populates `stats` rather than needing a new field.
            let mut out = BTreeMap::new();
            for field in fields {
                if let Some(stats) = self.stats.get(*field) {
                    if let (Some(min), Some(max)) = (stats.min, stats.max) {
                        out.insert((*field).to_string(), max - min);
                    }
                }
            }
            Ok(out)
        }
    }

    #[async_trait::async_trait]
    impl HistoryStore for TestAuditStore {
        fn record(&self, _point: HistPoint) {}

        fn record_alert(&self, _alert: AlertRecord) {}

        fn record_flex_audit(&self, audit: FlexAuditRecord) {
            self.audits
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(audit);
        }

        async fn series(&self, _query: SeriesQuery) -> Result<Vec<SeriesPoint>, String> {
            Ok(vec![])
        }

        async fn stats(
            &self,
            _site: &str,
            _battery: Option<&str>,
            _field: &str,
            _from_ms: i64,
            _to_ms: i64,
        ) -> Result<FieldStats, String> {
            Ok(FieldStats::default())
        }

        async fn alert_history(
            &self,
            _site: Option<&str>,
            _from_ms: i64,
            _to_ms: i64,
        ) -> Result<Vec<AlertRecord>, String> {
            Ok(vec![])
        }
    }

    impl ConfigService for TestConfigService {
        fn is_shadow(&self) -> bool { self.shadow }
        fn snapshot(&self) -> AppConfig {
            self.config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn commit_sites(&self, sites: Vec<Site>) -> Result<(), String> {
            self.config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .sites = sites;
            Ok(())
        }

        fn commit_topology(&self, sites: Vec<Site>, orphans: Vec<Inverter>) -> Result<(), String> {
            let mut config = self
                .config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            config.sites = sites;
            config.orphans = orphans;
            Ok(())
        }

        fn commit_models(&self, models: BTreeMap<String, ModelMap>) -> Result<(), String> {
            self.config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .models = models;
            Ok(())
        }
    }

    fn service() -> Svc {
        Arc::new(TestConfigService {
            shadow: false,
            config: Mutex::new(AppConfig {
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
                sites: vec![],
                orphans: vec![],
                models: BTreeMap::new(),
            }),
        })
    }

    #[test]
    fn shadow_configuration_writes_are_forbidden() {
        let shadow: Svc = Arc::new(TestConfigService {
            shadow: true,
            config: Mutex::new(service().snapshot()),
        });
        assert_eq!(shadow_write_forbidden(&shadow).unwrap_err().0, StatusCode::FORBIDDEN);
    }

    fn plant_input(inverters: Vec<Inverter>) -> PlantInput {
        PlantInput {
            id: "site-1".into(),
            name: "Site 1".into(),
            meta: SiteMeta::default(),
            inverters,
        }
    }

    fn inverter(id: &str, source: Option<DataSource>) -> Inverter {
        Inverter {
            id: id.into(),
            name: id.into(),
            manufacturer: "Test".into(),
            model: "Test".into(),
            source,
            batteries: vec![],
        }
    }

    fn site(inverters: Vec<Inverter>) -> Site {
        Site {
            id: "site-1".into(),
            name: "Site 1".into(),
            inverters,
            meta: SiteMeta::default(),
            alert_rules: vec![],
            peripherals: vec![],
            vpp: None,
            octopus: None, energy_provider: None, tariff: None,
        }
    }

    fn vpp(axle_api_key: &str) -> VppSettings {
        VppSettings {
            foxess_device_sn: "FOX-123".into(),
            foxess_api_key: "${FOXESS_API_KEY}".into(),
            axle_api_key: axle_api_key.into(),
            charge_power_w: 3_000.0,
            discharge_power_w: 3_000.0,
            min_soc_pct: 10.0,
            max_soc_pct: 90.0,
            remove_event_after_use: false,
        }
    }

    fn axle_sources(result: Result<Vec<AxleEvent>, String>) -> AxleEventSources {
        Arc::new(TestAxleEventSourceFactory { result })
    }

    fn source() -> DataSource {
        DataSource::ModbusTcp {
            host: "127.0.0.1".into(),
            port: 502,
            unit: 1,
            map: "test".into(),
        }
    }

    fn foxess_source() -> DataSource {
        DataSource::FoxessCloud {
            device_sn: "FOX-123".into(),
            api_key: "unused-in-dry-run".into(),
            poll_ms: None,
            pv_source: Default::default(),
        }
    }

    fn settings(work_mode: &str) -> FoxessSettings {
        FoxessSettings {
            work_mode: work_mode.into(),
            scheduler_enabled: false,
            max_group_count: 0,
            default_filler_group_present: false,
            groups: vec![],
        }
    }

    fn schedule_group() -> FoxessScheduleGroup {
        FoxessScheduleGroup {
            start_hour: 17,
            start_minute: 0,
            end_hour: 19,
            end_minute: 15,
            work_mode: "ForceCharge".into(),
            force_power_w: Some(3_000.0),
            target_soc_pct: Some(90.0),
            min_soc_on_grid_pct: Some(10.0),
            max_soc_pct: Some(95.0),
            temporary: false,
        }
    }

    fn flex_event(code: &str, start_ms: i64, end_ms: i64) -> crate::domain::FlexEvent {
        crate::domain::FlexEvent {
            code: code.into(),
            name: code.into(),
            start_ms,
            end_ms,
            kind: FlexEventKind::FreeElectricity,
            joined: false,
            provider: "octopus".into(),
            upstream_confirmed: false,
            octopus_confirmed: false,
            capacity_status: crate::domain::FlexCapacityStatus::Unknown,
            reward_points_per_kwh: None,
        }
    }

    #[test]
    fn octopus_response_keeps_the_latest_finished_event_and_sorts_stably() {
        let visible = visible_octopus_events(
            &[
                flex_event("PAST-OLD", 10, 20),
                flex_event("FUTURE-B", 300, 400),
                flex_event("PAST-LATEST", 40, 90),
                flex_event("FUTURE-A", 200, 250),
            ],
            100,
        );

        assert_eq!(
            visible
                .iter()
                .map(|(event, finished)| (event.code.as_str(), *finished))
                .collect::<Vec<_>>(),
            vec![
                ("PAST-LATEST", true),
                ("FUTURE-A", false),
                ("FUTURE-B", false)
            ]
        );
    }

    fn alert_record(severity: &str, active: bool, ts_ms: i64) -> AlertRecord {
        AlertRecord {
            site: "site-1".into(),
            device: "battery-1".into(),
            code: format!("{severity}-{active}"),
            severity: severity.into(),
            message: "test alert".into(),
            active,
            ts_ms,
        }
    }

    #[test]
    fn plant_status_is_absent_without_live_telemetry() {
        assert!(build_plant(&site(vec![inverter("inv-1", Some(source()))]))
            .status
            .is_none());
    }

    #[tokio::test]
    async fn octopus_events_are_501_when_the_site_is_unconfigured() {
        let config = service().snapshot();
        let svc: Svc = Arc::new(TestConfigService {
            shadow: false,
            config: Mutex::new(config),
        });
        svc.commit_sites(vec![site(vec![])])
            .expect("configure test site");
        let events: FlexEvents = Arc::new(TestFlexEventReader { result: Ok(vec![]) });

        let error = get_octopus_events(Extension(auth::decide(auth::Ingress::AdminNetwork, None)), Path("site-1".into()), State(svc), State(events))
            .await
            .expect_err("missing Octopus config must not look like an empty event list");

        assert_eq!(error.0, StatusCode::NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn octopus_events_are_503_when_the_latest_poll_failed() {
        let mut config = service().snapshot();
        let mut configured_site = site(vec![]);
        configured_site.octopus = Some(crate::domain::OctopusSiteCfg {
            api_key: "${OCTOPUS_API_KEY}".into(),
            account_number: "A-TEST".into(),
            supply_point: "1234567890123".into(),
            max_happy_hours_per_weekend: 2,
            policy: crate::domain::FlexPolicy {
                auto_join: false,
                dry_run: true,
                charge_power_w: Some(4_000.0),
                discharge_power_w: None,
                free_import_cap_kwh: Some(16.0),
                target_soc_pct: Some(90.0),
                discharge_floor_soc_pct: None,
                timezone: "Europe/London".into(),
                actions: crate::domain::FlexActionMap::default(),
                ..Default::default()
            },
            ..Default::default()
        });
        config.sites = vec![configured_site];
        let svc: Svc = Arc::new(TestConfigService {
            shadow: false,
            config: Mutex::new(config),
        });
        let events: FlexEvents = Arc::new(TestFlexEventReader {
            result: Err("Octopus unavailable".into()),
        });

        let error = get_octopus_events(Extension(auth::decide(auth::Ingress::AdminNetwork, None)), Path("site-1".into()), State(svc), State(events))
            .await
            .expect_err("upstream failure must be distinguishable from no events");

        assert_eq!(error.0, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn rest_exposes_raw_confirmation_separately_from_local_joined() {
        let mut config = service().snapshot();
        let mut configured = site(vec![]);
        configured.octopus = Some(serde_json::from_value(serde_json::json!({
            "api_key": "${PATH}", "account_number": "A-TEST", "supply_point": "1234567890123"
        })).unwrap());
        config.sites = vec![configured];
        let svc: Svc = Arc::new(TestConfigService { shadow: false, config: Mutex::new(config) });
        // Tomorrow at noon UTC keeps both one-hour fixtures on one local day
        // regardless of when the test runs, including either side of DST.
        let start = (now_ms() / 86_400_000 + 1) * 86_400_000 + 12 * 3_600_000;
        let events: FlexEvents = Arc::new(TestFlexEventReader {
            result: Ok([false, true].into_iter().enumerate().map(|(index, confirmed)| {
                crate::domain::FlexEvent {
                    code: format!("WHH-{index}"), kind: FlexEventKind::WeekendHappyHour,
                    joined: true, octopus_confirmed: confirmed,
                    ..flex_event("unused", start + index as i64 * 3_600_000, start + (index as i64 + 1) * 3_600_000)
                }
            }).collect()),
        });
        let Json(response) = get_octopus_events(Extension(auth::decide(auth::Ingress::AdminNetwork, None)), Path("site-1".into()), State(svc), State(events)).await.unwrap();
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(json["events"][0]["joined"], true);
        assert_eq!(json["events"][0]["octopus_confirmed"], false);
        assert!(json["events"][0]["intended_action"].is_null(), "unconfirmed booking must not advertise a charge");
        assert_eq!(json["events"][1]["octopus_confirmed"], true);
        assert_eq!(json["events"][1]["intended_action"]["type"], "group");
    }

    #[tokio::test]
    async fn rest_policy_warnings_and_group_intent_flags() {
        let start = (now_ms() / 86_400_000 + 1) * 86_400_000 + 12 * 3_600_000;
        for action in [
            crate::domain::FlexAction::NoAction,
            crate::domain::FlexAction::ForceCharge,
            crate::domain::FlexAction::ForceDischarge,
        ] {
            let mut config = service().snapshot();
            let mut configured = site(vec![]);
            let mut policy = crate::domain::OctopusSiteCfg {
                policy: crate::domain::FlexPolicy {
                    auto_join: true,
                    ..Default::default()
                },
                ..Default::default()
            };
            policy.actions.weekend_happy_hour = action;
            let expected_warnings = crate::domain::policy_warnings(&policy);
            configured.octopus = Some(policy);
            config.sites = vec![configured];
            let svc: Svc = Arc::new(TestConfigService {
                shadow: false,
                config: Mutex::new(config),
            });
            let events: FlexEvents = Arc::new(TestFlexEventReader {
                result: Ok([(false, false), (true, false), (false, true), (true, true)]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (joined, confirmed))| crate::domain::FlexEvent {
                        code: format!("UNSPECIFIED-{index}"),
                        kind: FlexEventKind::WeekendHappyHour,
                        joined,
                        octopus_confirmed: confirmed,
                        ..flex_event("unused", start, start + 3_600_000)
                    })
                    .collect()),
            });
            let Json(response) = get_octopus_events(
                Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
                Path("site-1".into()),
                State(svc),
                State(events),
            )
            .await
            .unwrap();
            assert_eq!(response.policy_warnings, expected_warnings.warnings);
            assert_eq!(response.policy_notices, expected_warnings.notices);
            let json = serde_json::to_value(&response).unwrap();
            assert_eq!(json["policy_warnings"], serde_json::json!(expected_warnings.warnings));
            assert_eq!(json["policy_notices"], serde_json::json!(expected_warnings.notices));
            assert_eq!(response.events.len(), 4);
            for event in response.events {
                assert_eq!(
                    event.will_change_inverter,
                    action == crate::domain::FlexAction::ForceCharge
                        && event.joined
                        && event.octopus_confirmed
                );
                if action == crate::domain::FlexAction::ForceDischarge {
                    assert!(event.intent_error.is_some());
                }
            }
        }
    }

    #[tokio::test]
    async fn octopus_events_expose_joined_kind_and_intent_without_credentials() {
        let mut config = service().snapshot();
        let mut configured_site = site(vec![]);
        configured_site.octopus = Some(crate::domain::OctopusSiteCfg {
            api_key: "${SECRET_OCTOPUS_KEY}".into(),
            account_number: "A-TEST".into(),
            supply_point: "1234567890123".into(),
            max_happy_hours_per_weekend: 2,
            policy: crate::domain::FlexPolicy {
                auto_join: false,
                dry_run: true,
                charge_power_w: Some(4_000.0),
                discharge_power_w: None,
                free_import_cap_kwh: Some(16.0),
                target_soc_pct: Some(90.0),
                discharge_floor_soc_pct: None,
                timezone: "Europe/London".into(),
                actions: crate::domain::FlexActionMap::default(),
                ..Default::default()
            },
            ..Default::default()
        });
        config.sites = vec![configured_site];
        let svc: Svc = Arc::new(TestConfigService {
            shadow: false,
            config: Mutex::new(config),
        });
        let start_ms = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2050, 6, 1, 10, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let events: FlexEvents = Arc::new(TestFlexEventReader {
            result: Ok(vec![crate::domain::FlexEvent {
                code: "FREE-2050".into(),
                name: "Free Electricity".into(),
                start_ms,
                end_ms: start_ms + 60 * 60 * 1_000,
                kind: FlexEventKind::FreeElectricity,
                joined: true,
                provider: "octopus".into(),
                upstream_confirmed: true,
                octopus_confirmed: true,
                capacity_status: crate::domain::FlexCapacityStatus::Unknown,
                reward_points_per_kwh: None,
            }]),
        });

        let Json(response) = get_octopus_events(Extension(auth::decide(auth::Ingress::AdminNetwork, None)), Path("site-1".into()), State(svc), State(events))
            .await
            .expect("cached events response");

        assert_eq!(response.events.len(), 1);
        assert_eq!(response.events[0].kind, FlexEventKind::FreeElectricity);
        assert!(response.events[0].joined);
        assert!(matches!(
            response.events[0].intended_action,
            Some(ScheduleIntent::Group(_))
        ));
        // The safety state must reach the UI, or the panel cannot honestly say
        // whether a planned ForceCharge would actually be written.
        assert!(response.dry_run, "site policy dry_run must be surfaced");
        assert!(
            !response.auto_join,
            "site policy auto_join must be surfaced"
        );
        let json = serde_json::to_string(&response).unwrap();
        assert!(!json.contains("SECRET_OCTOPUS_KEY"));
        assert!(!json.contains("api_key"));
    }

    #[tokio::test]
    async fn axle_events_are_not_configured_without_a_vpp_key() {
        let svc = service();
        let mut unconfigured = site(vec![]);
        unconfigured.vpp = Some(vpp(""));
        svc.commit_sites(vec![unconfigured])
            .expect("configure test site");

        let Json(response) = get_axle_events(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(svc),
            State(axle_sources(Ok(vec![]))),
            State(Arc::new(AxleEventsCache::new(AXLE_EVENTS_TTL))),
        )
        .await
        .expect("unconfigured site is an ordinary 200 response");

        assert!(!response.configured);
        assert!(response.events.is_empty());
        assert_eq!(response.error, None);
    }

    #[tokio::test]
    async fn axle_events_expose_active_and_upcoming_events_without_credentials() {
        let svc = service();
        let mut configured = site(vec![]);
        configured.vpp = Some(vpp("fixture-key"));
        svc.commit_sites(vec![configured]).unwrap();
        let now = now_ms();
        let event = AxleEvent {
            start_ms: now + 60_000,
            end_ms: now + 120_000,
            direction: crate::domain::AxleDirection::Export,
            opted_out: true,
            updated_at_ms: Some(now - 1_000),
        };
        let active = AxleEvent {
            start_ms: now - 60_000,
            end_ms: now + 60_000,
            direction: crate::domain::AxleDirection::Import,
            opted_out: false,
            updated_at_ms: None,
        };

        let Json(response) = get_axle_events(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(svc),
            State(axle_sources(Ok(vec![event, active]))),
            State(Arc::new(AxleEventsCache::new(AXLE_EVENTS_TTL))),
        )
        .await
        .expect("configured source response");

        assert!(response.configured);
        assert_eq!(response.error, None);
        assert_eq!(response.events.len(), 2);
        assert_eq!(
            response.events[0].direction,
            crate::domain::AxleDirection::Export
        );
        assert!(response.events[0].opted_out);
        assert_eq!(response.events[0].state, AxleEventState::Upcoming);
        assert_eq!(response.events[0].updated_at_ms, Some(now - 1_000));
        assert_eq!(response.events[1].state, AxleEventState::Active);
        let json = serde_json::to_string(&response).unwrap();
        assert!(!json.contains("fixture-key"));
    }

    #[tokio::test]
    async fn axle_upstream_errors_are_a_200_response_with_an_error_field() {
        let svc = service();
        let mut configured = site(vec![]);
        configured.vpp = Some(vpp("fixture-key"));
        svc.commit_sites(vec![configured]).unwrap();

        let Json(response) = get_axle_events(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(svc),
            State(axle_sources(Err("fixture-key caused HTTP 503".into()))),
            State(Arc::new(AxleEventsCache::new(AXLE_EVENTS_TTL))),
        )
        .await
        .expect("upstream failure must not turn the panel into a hard failure");

        assert!(response.configured);
        assert!(response.events.is_empty());
        assert_eq!(
            response.error.as_deref(),
            Some("[redacted] caused HTTP 503")
        );
        assert!(!response.error.unwrap().contains("fixture-key"));
    }

    #[tokio::test]
    async fn an_empty_resolved_axle_key_is_a_200_response_with_an_error_field() {
        let svc = service();
        let mut configured = site(vec![]);
        configured.vpp = Some(vpp("${AXLE_TEST_UNSET_KEY_8F584F0E}"));
        svc.commit_sites(vec![configured]).unwrap();

        let Json(response) = get_axle_events(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(svc),
            State(axle_sources(Ok(vec![]))),
            State(Arc::new(AxleEventsCache::new(AXLE_EVENTS_TTL))),
        )
        .await
        .expect("empty resolved key must not make the dashboard request fail");

        assert!(response.configured);
        assert!(response.events.is_empty());
        assert_eq!(
            response.error.as_deref(),
            Some("Axle API-key reference is unset or empty")
        );
    }

    #[tokio::test]
    async fn axle_ended_events_are_filtered_out() {
        let svc = service();
        let mut configured = site(vec![]);
        configured.vpp = Some(vpp("fixture-key"));
        svc.commit_sites(vec![configured]).unwrap();
        let now = now_ms();
        let ended = AxleEvent {
            start_ms: now - 120_000,
            end_ms: now - 60_000,
            direction: crate::domain::AxleDirection::Import,
            opted_out: false,
            updated_at_ms: None,
        };

        let Json(response) = get_axle_events(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(svc),
            State(axle_sources(Ok(vec![ended]))),
            State(Arc::new(AxleEventsCache::new(AXLE_EVENTS_TTL))),
        )
        .await
        .expect("ended event response");

        assert!(response.configured);
        assert!(response.events.is_empty());
        assert_eq!(response.error, None);
    }

    #[tokio::test]
    async fn axle_events_return_404_for_an_unknown_plant() {
        let error = get_axle_events(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("missing".into()),
            State(service()),
            State(axle_sources(Ok(vec![]))),
            State(Arc::new(AxleEventsCache::new(AXLE_EVENTS_TTL))),
        )
        .await
        .expect_err("unknown plant must keep the neighbouring handler's 404 behaviour");

        assert_eq!(error.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn axle_events_ttl_hit_avoids_a_second_fetch() {
        let cache = AxleEventsCache::new(Duration::from_secs(60));
        let fetches = AtomicUsize::new(0);
        let first = cache
            .get_or_fetch("site-1", || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(vec![AxleEvent {
                    start_ms: 100,
                    end_ms: 200,
                    direction: crate::domain::AxleDirection::Export,
                    opted_out: false,
                    updated_at_ms: None,
                }])
            })
            .await
            .unwrap();
        let second = cache
            .get_or_fetch("site-1", || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(vec![])
            })
            .await
            .unwrap();

        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        assert_eq!(second, first);
    }

    #[tokio::test]
    async fn scheduler_writes_are_501_without_a_foxess_source() {
        let svc = service();
        svc.commit_sites(vec![site(vec![inverter("inv-1", Some(source()))])])
            .expect("configure test site");

        let flag_error = set_foxess_scheduler_flag(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(Arc::clone(&svc)),
            State(None),
            Ok(Json(SchedulerFlagInput { enabled: true })),
        )
        .await
        .expect_err("a non-FoxESS plant cannot mutate a scheduler");
        let delete_error = delete_foxess_scheduler_group(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(svc),
            State(None),
            Ok(Json(schedule_group())),
        )
        .await
        .expect_err("a non-FoxESS plant cannot delete a scheduler group");

        assert_eq!(flag_error.0, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(delete_error.0, StatusCode::NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn scheduler_delete_rejects_bad_group_identity_with_400() {
        let svc = service();
        svc.commit_sites(vec![site(vec![])])
            .expect("configure test site");
        let mut invalid = schedule_group();
        invalid.end_hour = 16;

        let error = delete_foxess_scheduler_group(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(svc),
            State(None),
            Ok(Json(invalid)),
        )
        .await
        .expect_err("an invalid period must be rejected before any upstream call");

        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert!(error.1.contains("empty or crosses midnight"));
    }

    #[tokio::test]
    async fn scheduler_upsert_rejects_documented_bounds_before_any_upstream_call() {
        let svc = service();
        svc.commit_sites(vec![site(vec![])])
            .expect("configure test site");
        let mut replacement = schedule_group();
        replacement.force_power_w = Some(30_001.0);

        let error = upsert_foxess_scheduler_group(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(svc),
            State(None),
            Ok(Json(SchedulerGroupUpsertInput {
                original: None,
                replacement,
            })),
        )
        .await
        .expect_err("invalid group must be rejected before a FoxESS client is built");

        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert_eq!(error.1, "fd_pwr must be between 0 and 30000");
    }

    /// Regression guard. These controls were briefly gated by the Octopus
    /// `dry_run` policy, which defaults to true and is absent on every real
    /// site — so the toggle and the delete button silently did nothing while
    /// reporting success. `dry_run` exists to restrain the unattended poll
    /// loop; a person clicking Delete has already decided, and the
    /// confirmation dialog is the gate.
    #[test]
    fn manual_scheduler_controls_are_never_gated_by_the_automation_dry_run() {
        let mut configured = site(vec![inverter("foxess", Some(foxess_source()))]);
        assert!(
            configured.octopus.is_none(),
            "the real sites carry no [site.octopus] block; that is the case that broke"
        );
        let control = foxess_scheduler_control(&configured).expect("FoxESS source is present");
        assert!(
            !control.dry_run,
            "a manual toggle/delete must actually reach the inverter"
        );

        // Even where the automation *is* configured and set to dry-run, an
        // explicit dashboard action is still a real action.
        configured.octopus = Some(crate::domain::OctopusSiteCfg {
            api_key: "${OCTOPUS_API_KEY}".into(),
            account_number: "A-TEST".into(),
            supply_point: "1234567890123".into(),
            max_happy_hours_per_weekend: 2,
            policy: crate::domain::FlexPolicy {
                auto_join: false,
                dry_run: true,
                charge_power_w: Some(4_000.0),
                discharge_power_w: None,
                target_soc_pct: Some(90.0),
                discharge_floor_soc_pct: None,
                free_import_cap_kwh: Some(16.0),
                timezone: "Europe/London".into(),
                actions: crate::domain::FlexActionMap::default(),
                ..Default::default()
            },
            ..Default::default()
        });
        let control = foxess_scheduler_control(&configured).expect("FoxESS source is present");
        assert!(!control.dry_run);
    }

    /// The audit trail must record a manual action even when it fails before
    /// any upstream call, so an operator sees the attempt. A site with no
    /// FoxESS source cannot reach the network, which keeps this test offline.
    #[tokio::test]
    async fn a_failed_manual_control_is_audited_without_touching_the_network() {
        let svc = service();
        svc.commit_sites(vec![site(vec![])])
            .expect("configure a site with no FoxESS source");
        let audit = Arc::new(TestAuditStore::default());
        let history: Arc<dyn HistoryStore> = audit.clone();

        let error = set_foxess_scheduler_flag(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(svc),
            State(Some(history)),
            Ok(Json(SchedulerFlagInput { enabled: true })),
        )
        .await
        .expect_err("a plant with no FoxESS source cannot be controlled");
        assert_eq!(error.0, StatusCode::NOT_IMPLEMENTED);

        let audits = audit
            .audits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "scheduler_flag");
        assert_eq!(audits[0].outcome, "failed");
        assert!(!audits[0].dry_run, "a manual action is never a dry run");
        assert_eq!(audits[0].event_code, "dashboard_manual");
    }

    #[tokio::test]
    async fn source_less_inverter_is_rejected_by_public_write_path() {
        let svc = service();
        let result = create_plant(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            State(Arc::clone(&svc)),
            Json(plant_input(vec![inverter("missing-source", None)])),
        )
        .await;
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("source-less inverter must be rejected"),
        };
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert!(error.1.contains("missing-source"));
        assert!(svc.snapshot().sites.is_empty());
    }

    #[tokio::test]
    async fn sourced_inverter_is_accepted_by_public_write_path() {
        let svc = service();
        let (status, Json(plant)) = create_plant(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            State(Arc::clone(&svc)),
            Json(plant_input(vec![inverter("sourced", Some(source()))])),
        )
        .await
        .expect("sourced inverter should be accepted");
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(plant.inverter_count, 1);
        assert!(svc.snapshot().sites[0].inverters[0].source.is_some());
    }

    #[tokio::test]
    async fn foxess_settings_ttl_hit_avoids_second_fetch() {
        let cache = FoxessSettingsCache::new(Duration::from_secs(60));
        let fetches = AtomicUsize::new(0);

        let first = cache
            .get_or_fetch("site-1", || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ()>(settings("SelfUse"))
            })
            .await
            .unwrap();
        let second = cache
            .get_or_fetch("site-1", || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ()>(settings("Feedin"))
            })
            .await
            .unwrap();

        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        assert_eq!(first.work_mode, "SelfUse");
        assert_eq!(second.work_mode, "SelfUse");
    }

    #[tokio::test]
    async fn energy_today_maps_counter_deltas_and_counts_faults() {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let field_stats = |max: f64| FieldStats {
            min: Some(0.0),
            max: Some(max),
            ..FieldStats::default()
        };
        let stats = BTreeMap::from([
            ("gridConsumption".to_string(), field_stats(12.0)),
            ("PVEnergyTotal".to_string(), field_stats(8.5)),
            ("generation".to_string(), field_stats(7.9)),
        ]);
        let records = [true, false]
            .into_iter()
            .map(|active| AlertRecord {
                site: "site-a".into(),
                ..alert_record("fault", active, now_ms)
            })
            .collect();
        let store: Arc<dyn HistoryStore> = Arc::new(TestHistoryStore {
            series: vec![],
            stats,
            records,
            error: None,
            requested: Mutex::new(vec![]),
        });

        let Json(energy) = energy_today(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-a".into()),
            State(Some(store.clone())),
            State(service()),
        )
        .await
        .expect("today's energy query should succeed");
        assert_eq!(energy.grid_consumption_kwh, Some(12.0));
        assert_eq!(energy.solar_generation_kwh, Some(8.5));
        assert_eq!(energy.inverter_generation_kwh, Some(7.9));
        assert_eq!(energy.fault_count, 1);

        // A reader scoped to a different site must not learn this one exists.
        let ctx = auth::decide(
            auth::Ingress::Loopback,
            Some((
                "reader@example.com".into(),
                auth::Role::ReadOnly,
                auth::Scope::Sites(vec!["elsewhere".into()]),
            )),
        );
        let Err(error) = energy_today(
            Extension(ctx),
            Path("site-a".into()),
            State(Some(store)),
            State(service()),
        )
        .await
        else {
            panic!("out-of-scope sites must be hidden");
        };
        assert_eq!(error.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn energy_today_selects_meter2_only_when_configured() {
        use crate::domain::FoxessPvSource;
        for (mode, expected) in [
            (FoxessPvSource::Strings, 0.0),
            (FoxessPvSource::Meter2, 1.282),
        ] {
            let mut source = foxess_source();
            let DataSource::FoxessCloud { pv_source, .. } = &mut source else {
                unreachable!()
            };
            *pv_source = mode;
            // Redaction must preserve the selection used by the admin editor.
            let DataSource::FoxessCloud { pv_source, .. } = redact(source.clone()) else {
                unreachable!()
            };
            assert_eq!(pv_source, mode);
            let mut cfg = service().snapshot();
            cfg.sites.push(site(vec![inverter("fox", Some(source))]));
            let svc: Svc = Arc::new(TestConfigService {
                shadow: false,
                config: Mutex::new(cfg),
            });
            let stats = [("PVEnergyTotal", 0.0), ("meterPower2", 1.282)]
                .into_iter()
                .map(|(field, value)| {
                    (
                        field.to_owned(),
                        FieldStats {
                            min: Some(0.0),
                            max: Some(value),
                            ..FieldStats::default()
                        },
                    )
                })
                .collect();
            let store: Arc<dyn HistoryStore> = Arc::new(TestHistoryStore {
                series: vec![],
                stats,
                records: vec![],
                error: None,
                requested: Mutex::new(vec![]),
            });
            let Json(energy) = energy_today(
                Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
                Path("site-1".into()),
                State(Some(store)),
                State(svc),
            )
            .await
            .unwrap();
            assert_eq!(energy.solar_generation_kwh, Some(expected));
        }
    }

    #[tokio::test]
    async fn alert_history_filters_by_severity_and_active_state() {
        let history = Arc::new(TestHistoryStore {
            series: vec![],
            stats: BTreeMap::new(),
            records: vec![
                alert_record("warning", true, 1_500),
                alert_record("warning", false, 1_400),
                alert_record("fault", true, 1_300),
            ],
            error: None,
            requested: Mutex::new(vec![]),
        });
        let store: Arc<dyn HistoryStore> = history.clone();

        let Json(alerts) = list_alerts(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            State(Some(store)),
            Query(AlertQuery {
                site: Some("site-1".into()),
                severity: Some("warning".into()),
                active: Some(true),
                from_ms: Some(1_000),
                to_ms: Some(2_000),
            }),
        )
        .await
        .expect("history query should succeed");

        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].severity, "warning");
        assert!(alerts[0].active);
        assert_eq!(alerts[0].recorded_at, 1);
        assert_eq!(
            *history
                .requested
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![(Some("site-1".into()), 1_000, 2_000)]
        );
    }

    #[tokio::test]
    async fn alert_history_honours_the_selected_date_window() {
        let history = Arc::new(TestHistoryStore {
            series: vec![],
            stats: BTreeMap::new(),
            records: vec![],
            error: None,
            requested: Mutex::new(vec![]),
        });
        let store: Arc<dyn HistoryStore> = history.clone();

        let Json(alerts) = list_alerts(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            State(Some(store)),
            Query(AlertQuery {
                from_ms: Some(1_000),
                to_ms: Some(1_000 + 7 * DAY_MS),
                ..AlertQuery::default()
            }),
        )
        .await
        .expect("the selected date range should be queried");

        assert!(alerts.is_empty());
        assert_eq!(
            *history
                .requested
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            vec![(None, 1_000, 1_000 + 7 * DAY_MS)]
        );
    }

    #[tokio::test]
    async fn alert_history_without_store_is_not_implemented() {
        let result = list_alerts(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            State(None::<Arc<dyn HistoryStore>>),
            Query(AlertQuery::default()),
        )
        .await;
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("disabled history must not look like an empty alert list"),
        };

        assert_eq!(error.0, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(error.1, "alert history is not enabled for this server");
    }

    #[tokio::test]
    async fn alert_history_store_failure_is_service_unavailable() {
        let store: Arc<dyn HistoryStore> = Arc::new(TestHistoryStore {
            series: vec![],
            stats: BTreeMap::new(),
            records: vec![],
            error: Some("database unavailable".into()),
            requested: Mutex::new(vec![]),
        });

        let error = match list_alerts(Extension(auth::decide(auth::Ingress::AdminNetwork, None)), State(Some(store)), Query(AlertQuery::default())).await {
            Err(error) => error,
            Ok(_) => panic!("configured store failure must surface"),
        };

        assert_eq!(error.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.1, "database unavailable");
    }

    #[tokio::test]
    async fn history_without_store_is_not_implemented() {
        let error = history_series(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            State(None::<Arc<dyn HistoryStore>>),
            State(service()),
            Query(HistoryQuery {
                site: "site-1".into(),
                battery: None,
                fields: "battery_soc_pct".into(),
                from_ms: Some(1_000),
                to_ms: Some(2_000),
                window_s: None,
            }),
        )
        .await
        .expect_err("disabled history must not look like an empty data set");

        assert_eq!(error.0, StatusCode::NOT_IMPLEMENTED);
    }

    async fn report_with_narrator(narrator: Narration) -> serde_json::Value {
        let store = Arc::new(TestHistoryStore {
            series: vec![],
            stats: BTreeMap::from([(
                "battery_soc_pct".into(),
                FieldStats {
                    min: Some(10.0),
                    max: Some(90.0),
                    mean: Some(50.0),
                    last: Some(90.0),
                    count: 4,
                },
            )]),
            records: vec![],
            error: None,
            requested: Mutex::new(vec![]),
        }) as Arc<dyn HistoryStore>;
        let response = plant_report(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(Some(store)),
            State(narrator),
            State(service()),
            State(Arc::new(TestFlexEventReader { result: Ok(vec![]) })),
            Query(ReportQuery { from_ms: None, to_ms: None, format: None, narrative: true }),
        )
        .await
        .expect("narration must not fail the report");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let report: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(report["stats"]["battery_soc_pct"]["count"], 4);
        report
    }

    async fn verify_narration(provider: &str, path: &str, fixture: &'static str, expected: &str) {
        use crate::adapters::registry::NarratorFactory;
        use std::sync::Once;

        const TEST_KEY: &str = "narrative-test-credential";
        static ENV: Once = Once::new();
        ENV.call_once(|| std::env::set_var("BESS_NARRATIVE_FIXTURE_KEY", TEST_KEY));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let provider_owned = provider.to_owned();
        let app = Router::new().route(&format!("/:case{path}"), axum::routing::post(
            move |Path(case): Path<String>, headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                let provider = provider_owned.clone();
                async move {
                    assert_eq!(body["model"], "fixture-model");
                    match provider.as_str() {
                        "ollama" => {
                            assert_eq!(headers["authorization"], format!("Bearer {TEST_KEY}"));
                            assert_eq!(body["stream"], false);
                            assert_eq!(body["think"], false);
                            assert_eq!(body["keep_alive"], "30m");
                            assert_eq!(body["options"]["num_predict"], 37);
                            assert_eq!(body["options"]["temperature"], 0.2);
                            assert!(body["prompt"].as_str().is_some_and(|prompt| !prompt.is_empty()));
                        }
                        "openai_compatible" => {
                            if case == "anonymous" {
                                assert!(!headers.contains_key("authorization"));
                            } else {
                                assert_eq!(headers["authorization"], format!("Bearer {TEST_KEY}"));
                            }
                            assert_eq!(body["stream"], false);
                            assert_eq!(body["max_tokens"], 37);
                            assert_eq!(body["messages"][0]["role"], "user");
                            assert!(body["messages"][0]["content"].is_string());
                        }
                        "anthropic" => {
                            assert_eq!(headers["x-api-key"], TEST_KEY);
                            assert_eq!(headers["anthropic-version"], "2023-06-01");
                            assert_eq!(body["max_tokens"], 37);
                            assert_eq!(body["messages"][0]["role"], "user");
                            assert!(body["messages"][0]["content"].is_string());
                        }
                        _ => panic!("unexpected provider"),
                    }
                    match case.as_str() {
                        "ok" | "anonymous" => (StatusCode::OK, fixture),
                        // Synthetic negative case with a deliberately invalid success body.
                        "invalid" => (StatusCode::OK, r#"{"error":"no text"}"#),
                        "slow" => {
                            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                            (StatusCode::OK, fixture)
                        }
                        _ => (StatusCode::BAD_GATEWAY, TEST_KEY),
                    }
                }
            }
        ));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut settings: crate::ports::NarrativeCfg = toml::from_str(&format!(
            "enabled = true\nprovider = {provider:?}\nmodel = 'fixture-model'\napi_key = '${{BESS_NARRATIVE_FIXTURE_KEY}}'\ntimeout_secs = 1\nmax_tokens = 37"
        )).unwrap();

        assert!(report_with_narrator(NarratorFactory::build(None)).await["narrative"].is_null());
        settings.url = Some(format!("http://{addr}/ok"));
        settings.enabled = false;
        assert!(report_with_narrator(NarratorFactory::build(Some(&settings))).await["narrative"].is_null());
        settings.enabled = true;
        assert_eq!(report_with_narrator(NarratorFactory::build(Some(&settings))).await["narrative"], expected);

        for case in ["invalid", "error", "slow"] {
            settings.url = Some(format!("http://{addr}/{case}"));
            let narrator = NarratorFactory::build(Some(&settings)).unwrap();
            let report = tokio::time::timeout(std::time::Duration::from_secs(3), report_with_narrator(Some(narrator)))
                .await.expect("narration should use the configured deadline");
            assert!(report["narrative"].is_null(), "{provider} {case}");
        }
        settings.url = Some(format!("http://{addr}/error"));
        let error = NarratorFactory::build(Some(&settings)).unwrap().narrate("hello").await.unwrap_err();
        assert!(error.contains("502"));
        assert!(!error.contains(TEST_KEY));
        if provider == "openai_compatible" {
            settings.url = Some(format!("http://{addr}/anonymous/v1/"));
            settings.api_key = None;
            assert_eq!(report_with_narrator(NarratorFactory::build(Some(&settings))).await["narrative"], expected);
        }
        server.abort();
    }

    #[tokio::test]
    async fn ollama_narrates_and_degrades_offline() {
        // PROVENANCE: https://docs.ollama.com/api/generate
        // documented shape, not a live capture.
        verify_narration("ollama", "/api/generate", r#"{"response":"  Summary.  ","done":true}"#, "Summary.").await;
    }

    #[tokio::test]
    async fn openai_compatible_narrates_and_degrades_offline() {
        // PROVENANCE: https://developers.openai.com/api/reference/resources/chat
        // documented shape, not a live capture.
        verify_narration("openai_compatible", "/v1/chat/completions",
            r#"{"choices":[{"message":{"role":"assistant","content":null}},{"message":{"role":"assistant","content":" Summary. "}}]}"#,
            "Summary.").await;
    }

    #[tokio::test]
    async fn anthropic_narrates_and_degrades_offline() {
        // PROVENANCE: https://platform.claude.com/docs/en/api/messages/create
        // documented shape, not a live capture.
        verify_narration("anthropic", "/v1/messages",
            r#"{"type":"message","role":"assistant","content":[{"type":"thinking","thinking":"example","signature":"example"},{"type":"text","text":"First."},{"type":"text","text":"Second."}]}"#,
            "First.\nSecond.").await;
    }

    #[test]
    fn report_field_classification_keeps_counters_and_readings_distinct() {
        let generation = report_field_definition("generation");
        assert_eq!(generation.unit, "kWh");
        assert_eq!(
            generation.classification,
            ReportFieldClassification::Cumulative
        );
        assert_eq!(
            report_field_definition("generationToday").classification,
            ReportFieldClassification::Cumulative
        );
        assert_eq!(
            report_field_definition("pv_power_w").classification,
            ReportFieldClassification::Instantaneous
        );
        assert_eq!(
            report_field_definition("battery_soc_pct").classification,
            ReportFieldClassification::Instantaneous
        );
        assert_eq!(
            report_field_definition("cell_mv_min").classification,
            ReportFieldClassification::Instantaneous
        );
    }

    #[test]
    fn cumulative_delta_uses_counter_range_only_when_ordered() {
        let stats = FieldStats {
            min: Some(24_122.0),
            max: Some(24_146.5),
            mean: Some(24_133.0),
            last: Some(24_146.5),
            count: 3,
        };
        let points = vec![
            SeriesPoint {
                t: 1,
                v: vec![Some(24_122.0)],
            },
            SeriesPoint {
                t: 2,
                v: vec![Some(24_130.0)],
            },
            SeriesPoint {
                t: 3,
                v: vec![Some(24_146.5)],
            },
        ];

        assert_eq!(cumulative_delta(&stats, &points, 0), Some(24.5));
    }

    #[test]
    fn cumulative_delta_rejects_a_counter_reset() {
        let stats = FieldStats {
            min: Some(2.0),
            max: Some(24_146.5),
            mean: Some(16_000.0),
            last: Some(5.0),
            count: 4,
        };
        let points = vec![
            SeriesPoint {
                t: 1,
                v: vec![Some(24_122.0)],
            },
            SeriesPoint {
                t: 2,
                v: vec![Some(24_146.5)],
            },
            SeriesPoint {
                t: 3,
                v: vec![Some(2.0)],
            },
            SeriesPoint {
                t: 4,
                v: vec![Some(5.0)],
            },
        ];

        assert_eq!(cumulative_delta(&stats, &points, 0), None);
    }

    #[test]
    fn instantaneous_report_fields_keep_their_statistics() {
        let stats = FieldStats {
            min: Some(100.0),
            max: Some(900.0),
            mean: Some(500.0),
            last: Some(750.0),
            count: 4,
        };
        let field = report_field("pv_power_w", stats.clone(), None);

        assert_eq!(
            field.classification,
            ReportFieldClassification::Instantaneous
        );
        assert_eq!(field.delta, None);
        assert_eq!(field.stats.mean, stats.mean);
    }

    #[test]
    fn report_prompt_uses_window_samples_and_cumulative_delta() {
        let report = PlantReport {
            plant: "site-1".into(),
            from_ms: 0,
            to_ms: 1,
            stats: BTreeMap::from([
                (
                    "battery_soc_pct".into(),
                    report_field(
                        "battery_soc_pct",
                        FieldStats {
                            min: Some(10.0),
                            max: Some(90.0),
                            mean: Some(50.0),
                            last: Some(90.0),
                            count: 4,
                        },
                        None,
                    ),
                ),
                (
                    "generation".into(),
                    report_field(
                        "generation",
                        FieldStats {
                            min: Some(100.0),
                            max: Some(123.0),
                            mean: Some(111.0),
                            last: Some(123.0),
                            count: 4,
                        },
                        Some(23.0),
                    ),
                ),
                (
                    "cell_mv_min".into(),
                    report_field("cell_mv_min", FieldStats::default(), None),
                ),
            ]),
            alert_counts: BTreeMap::new(),
            narrative: None, cost: None,
        };

        let prompt = report_prompt(&report, &service());

        assert!(
            prompt.contains("Period: 1 Jan 1970 01:00 to 1 Jan 1970 01:00 (UK time)"),
            "{prompt}"
        );
        assert!(prompt.contains(
            "- Battery state of charge: min 10.0 %, max 90.0 %, mean 50.0 %, last 90.0 %"
        ));
        assert!(
            prompt.contains("- Energy generated: 23.0 kWh over the period"),
            "{prompt}"
        );
        assert!(!prompt.contains("mean 111.0 kWh"), "{prompt}");
        assert!(
            prompt.contains("Not recorded by this system: lowest cell voltage."),
            "{prompt}"
        );
        assert!(prompt.contains("- Alerts: none"));
    }

    fn prompt_report() -> PlantReport {
        PlantReport {
            plant: "site-1".into(),
            from_ms: chrono::DateTime::parse_from_rfc3339("2026-07-01T00:00:00Z")
                .unwrap()
                .timestamp_millis(),
            to_ms: chrono::DateTime::parse_from_rfc3339("2026-07-02T00:00:00Z")
                .unwrap()
                .timestamp_millis(),
            stats: BTreeMap::new(),
            alert_counts: BTreeMap::new(),
            narrative: None, cost: None,
        }
    }

    fn prompt_reading(field: &str, value: f64) -> ReportField {
        report_field(
            field,
            FieldStats {
                min: Some(value),
                max: Some(value),
                mean: Some(value),
                last: Some(value),
                count: 4,
            },
            Some(value),
        )
    }

    #[test]
    fn report_prompt_labels_every_known_field_and_hides_raw_ids() {
        let mut report = prompt_report();
        report.stats = REPORT_FIELDS
            .iter()
            .map(|field| ((*field).into(), prompt_reading(field, 1.0)))
            .collect();
        let prompt = report_prompt(&report, &service());
        for label in [
            "Battery state of charge",
            "Energy generated",
            "Inverter power",
            "Solar power",
            "Battery power",
            "Highest cell voltage",
            "Lowest cell voltage",
            "Energy generated today",
            "Highest battery temperature",
            "Lowest battery temperature",
        ] {
            assert!(prompt.contains(&format!("- {label}:")), "{label}: {prompt}");
        }
        for field in REPORT_FIELDS {
            assert!(!prompt.contains(field), "raw field {field}: {prompt}");
        }
        assert!(!prompt.contains("Not recorded"), "{prompt}");
        report.stats.insert(
            "custom_sensor".into(),
            prompt_reading("custom_sensor", 12.34567),
        );
        assert!(report_prompt(&report, &service()).contains("- custom sensor: min 12.35 units"));
    }

    #[test]
    fn report_prompt_rounds_power_percent_energy_and_other_units() {
        for (value, unit, expected) in [
            (999.0, "W", "999 W"),
            (1000.0, "W", "1.0 kW"),
            (-999.0, "W", "-999 W"),
            (-1000.0, "W", "-1.0 kW"),
            (-10412.345, "W", "-10.4 kW"),
            (355.8, "W", "356 W"),
            (68.57618196265395, "%", "68.6 %"),
            (241.60000000000218, "kWh", "241.6 kWh"),
            (32.123456, "°C", "32.12 °C"),
            (3300.0, "mV", "3300 mV"),
        ] {
            assert_eq!(report_number(value, unit), expected);
        }
        let mut report = prompt_report();
        report.stats.insert(
            "inverter_power_w".into(),
            report_field(
                "inverter_power_w",
                FieldStats {
                    min: Some(-10412.345),
                    max: Some(10900.0),
                    mean: Some(355.8),
                    last: Some(505.0),
                    count: 4,
                },
                None,
            ),
        );
        report.stats.insert(
            "battery_soc_pct".into(),
            prompt_reading("battery_soc_pct", 68.57618196265395),
        );
        report.stats.insert(
            "generation".into(),
            prompt_reading("generation", 241.60000000000218),
        );
        let prompt = report_prompt(&report, &service());
        assert!(
            prompt.contains("- Inverter power: min -10.4 kW, max 10.9 kW, mean 356 W, last 505 W"),
            "{prompt}"
        );
        assert!(prompt.contains("- Battery state of charge: min 68.6 %"));
        assert!(prompt.contains("- Energy generated: 241.6 kWh over the period"));
    }

    #[test]
    fn report_prompt_groups_missing_fields_on_one_final_line() {
        let mut report = prompt_report();
        for field in ["battery_power_w", "cell_mv_max", "temp_min_c"] {
            report.stats.insert(
                field.into(),
                report_field(field, FieldStats::default(), None),
            );
        }
        report
            .stats
            .insert("pv_power_w".into(), prompt_reading("pv_power_w", 0.0));
        let prompt = report_prompt(&report, &service());
        assert_eq!(prompt.matches("Not recorded by this system:").count(), 1);
        assert!(prompt.ends_with("Not recorded by this system: battery power, highest cell voltage, lowest battery temperature."), "{prompt}");
        let recorded = prompt
            .split("Recorded:\n")
            .nth(1)
            .unwrap()
            .split("\n\n")
            .next()
            .unwrap();
        assert_eq!(
            recorded,
            "- Solar power: min 0 W, max 0 W, mean 0 W, last 0 W\n- Alerts: none"
        );
    }

    #[test]
    fn report_prompt_uses_display_name_fallback_and_site_timezone() {
        let svc = service();
        let report = prompt_report();
        let fallback = report_prompt(&report, &svc);
        assert!(fallback.contains("Site: site-1\n"));
        assert!(fallback.contains("Period: 1 Jul 2026 01:00 to 2 Jul 2026 01:00 (UK time)"));
        let mut configured = site(vec![]);
        configured.name = "Site A".into();
        svc.commit_sites(vec![configured.clone()]).unwrap();
        assert!(report_prompt(&report, &svc).contains("Site: Site A\n"));
        configured.octopus = Some(crate::domain::OctopusSiteCfg {
            policy: crate::domain::FlexPolicy {
                timezone: "America/New_York".into(),
                ..Default::default()
            },
            ..crate::domain::OctopusSiteCfg::default()
        });
        svc.commit_sites(vec![configured.clone()]).unwrap();
        assert!(report_prompt(&report, &svc)
            .contains("Period: 30 Jun 2026 20:00 to 1 Jul 2026 20:00 (America/New_York)"));
        configured.name.clear();
        svc.commit_sites(vec![configured]).unwrap();
        assert!(report_prompt(&report, &svc).contains("Site: site-1\n"));
    }

    #[test]
    fn report_prompt_keeps_unverified_counters_recorded_and_formats_alerts() {
        let mut report = prompt_report();
        let mut counter = prompt_reading("generation", 123.0);
        counter.delta = None;
        report.stats.insert("generation".into(), counter);
        report.alert_counts = BTreeMap::from([
            ("fault".into(), 2),
            ("warning".into(), 0),
            ("info".into(), 3),
        ]);
        let prompt = report_prompt(&report, &service());
        assert!(
            prompt.contains(
                "Recorded:\n- Energy generated: total unavailable (counter could not be verified)"
            ),
            "{prompt}"
        );
        assert!(!prompt.contains("Not recorded"));
        assert!(prompt.contains("- Alerts: 2 fault, 3 info"));
        assert!(!prompt.contains("0 warning"));
        report.alert_counts = BTreeMap::from([("fault".into(), 0)]);
        assert!(report_prompt(&report, &service()).ends_with("- Alerts: none"));
    }

    /// The REDACTED sentinel is what the API shows instead of a secret. If a
    /// client echoes it back on update, the stored secret must be preserved —
    /// writing `***` in as the real key would break auth silently.
    #[test]
    fn redacted_secret_is_not_written_back_as_the_key() {
        let current = DataSource::FoxessCloud {
            device_sn: "SN1".into(),
            api_key: "${FOXESS_APIKEY}".into(),
            poll_ms: None,
            pv_source: Default::default(),
        };
        let mut incoming = DataSource::FoxessCloud {
            device_sn: "SN1".into(),
            api_key: REDACTED.into(),
            poll_ms: None,
            pv_source: Default::default(),
        };

        keep_password_if_redacted(&mut incoming, &current);

        let DataSource::FoxessCloud { api_key, .. } = &incoming else {
            panic!("variant changed");
        };
        assert_eq!(api_key, "${FOXESS_APIKEY}");
    }

    /// A genuinely new key must still replace the old one.
    #[test]
    fn a_real_new_secret_replaces_the_stored_one() {
        let current = DataSource::FoxessCloud {
            device_sn: "SN1".into(),
            api_key: "${OLD}".into(),
            poll_ms: None,
            pv_source: Default::default(),
        };
        let mut incoming = DataSource::FoxessCloud {
            device_sn: "SN1".into(),
            api_key: "${NEW}".into(),
            poll_ms: None,
            pv_source: Default::default(),
        };

        keep_password_if_redacted(&mut incoming, &current);

        let DataSource::FoxessCloud { api_key, .. } = &incoming else {
            panic!("variant changed");
        };
        assert_eq!(api_key, "${NEW}");
    }

    /// An inverted range must not masquerade as "nothing recorded".
    #[test]
    fn inverted_time_window_is_rejected() {
        let error = history_window(Some(2_000), Some(1_000))
            .expect_err("from after to must not read as an empty result");

        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert!(history_window(Some(1_000), Some(2_000)).is_ok());
        // Defaulted window (last 24 h) must still be valid.
        assert!(history_window(None, None).is_ok());
    }

    #[tokio::test]
    async fn report_without_store_is_not_implemented() {
        let error = plant_report(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(None::<Arc<dyn HistoryStore>>),
            State(None::<Arc<dyn Narrator>>),
            State(service()),
            State(Arc::new(TestFlexEventReader { result: Ok(vec![]) })),
            Query(ReportQuery::default()),
        )
        .await
        .expect_err("disabled history must not look like an empty report");

        assert_eq!(error.0, StatusCode::NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn history_rejects_an_empty_field_list() {
        let error = history_series(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            State(None::<Arc<dyn HistoryStore>>),
            State(service()),
            Query(HistoryQuery {
                site: "site-1".into(),
                battery: None,
                fields: " ,  ,".into(),
                from_ms: None,
                to_ms: None,
                window_s: None,
            }),
        )
        .await
        .expect_err("an empty field list must be rejected before querying a store");

        assert_eq!(error.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn report_stat_without_points_serialises_null_not_zero() {
        let store: Arc<dyn HistoryStore> = Arc::new(TestHistoryStore {
            series: vec![],
            stats: BTreeMap::new(),
            records: vec![],
            error: None,
            requested: Mutex::new(vec![]),
        });
        let response = plant_report(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(Some(store)),
            State(None::<Arc<dyn Narrator>>),
            State(service()),
            State(Arc::new(TestFlexEventReader { result: Ok(vec![]) })),
            Query(ReportQuery {
                from_ms: Some(1_000),
                to_ms: Some(2_000),
                format: None,
                narrative: false,
            }),
        )
        .await
        .expect("report query should succeed");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("report body should be readable");
        let report: serde_json::Value = serde_json::from_slice(&body).unwrap();

        assert!(report["stats"]["battery_soc_pct"]["min"].is_null());
        assert!(report["stats"]["battery_soc_pct"]["max"].is_null());
        assert!(report["stats"]["battery_soc_pct"]["mean"].is_null());
        assert!(report["stats"]["battery_soc_pct"]["last"].is_null());
        assert_eq!(report["stats"]["battery_soc_pct"]["count"], 0);
        assert_eq!(
            report["stats"]["generation"]["classification"],
            "cumulative"
        );
        assert!(report["stats"]["generation"]["delta"].is_null());
        assert_eq!(report["stats"]["generation"]["count"], 0);
    }

    #[tokio::test]
    async fn report_json_uses_a_verified_cumulative_delta() {
        let store: Arc<dyn HistoryStore> = Arc::new(TestHistoryStore {
            series: vec![
                SeriesPoint {
                    t: 1_000,
                    v: vec![Some(24_122.0), None],
                },
                SeriesPoint {
                    t: 2_000,
                    v: vec![Some(24_146.5), None],
                },
            ],
            stats: BTreeMap::from([(
                "generation".into(),
                FieldStats {
                    min: Some(24_122.0),
                    max: Some(24_146.5),
                    mean: Some(24_133.0),
                    last: Some(24_146.5),
                    count: 2,
                },
            )]),
            records: vec![],
            error: None,
            requested: Mutex::new(vec![]),
        });
        let response = plant_report(
            Extension(auth::decide(auth::Ingress::AdminNetwork, None)),
            Path("site-1".into()),
            State(Some(store)),
            State(None::<Arc<dyn Narrator>>),
            State(service()),
            State(Arc::new(TestFlexEventReader { result: Ok(vec![]) })),
            Query(ReportQuery {
                from_ms: Some(1_000),
                to_ms: Some(2_000),
                format: None,
                narrative: false,
            }),
        )
        .await
        .expect("report query should succeed");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("report body should be readable");
        let report: serde_json::Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(
            report["stats"]["generation"]["classification"],
            "cumulative"
        );
        assert_eq!(report["stats"]["generation"]["delta"], 24.5);
        assert_eq!(report["stats"]["generation"]["mean"], 24_133.0);
    }

    #[tokio::test]
    async fn report_csv_quotes_a_value_containing_a_comma() {
        let store: Arc<dyn HistoryStore> = Arc::new(TestHistoryStore {
            series: vec![],
            stats: BTreeMap::new(),
            records: vec![],
            error: None,
            requested: Mutex::new(vec![]),
        });
        // Exercise CSV escaping directly: commas are no longer valid request ids.
        let report = build_report(store.as_ref(), "site,one", 1_000, 2_000).await.unwrap();
        let response = csv_report_response(&report).expect("CSV rendering should succeed");
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/csv; charset=utf-8"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("CSV body should be readable");
        let csv = String::from_utf8(body.to_vec()).unwrap();

        assert!(csv.contains("\"site,one\",1000,2000,stats"));
        assert!(csv.contains(",battery_soc_pct,instantaneous,"));
    }
}
