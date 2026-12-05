//! Per-site integration management. All writes use the same role and shadow guards.
use super::*;
use crate::{
    adapters::{registry::EnergyProviderFactory, site_secrets},
    domain::OctopusSiteCfg,
    ports::FlexEventSource,
};
use std::sync::Mutex;

type ApiError = (StatusCode, String);
type SourceFactory =
    dyn Fn(&OctopusSiteCfg, String) -> Result<Arc<dyn FlexEventSource>, String> + Send + Sync;

pub(crate) struct IntegrationRuntime {
    pub(super) edits: tokio::sync::Mutex<()>,
    attempts: Mutex<HashMap<String, Vec<Instant>>>,
    pub(crate) factory: Arc<SourceFactory>,
}
impl Default for IntegrationRuntime {
    fn default() -> Self {
        Self {
            edits: Default::default(),
            attempts: Default::default(),
            factory: Arc::new(|cfg, key| {
                EnergyProviderFactory::octopus("", cfg, Some(key))
            }),
        }
    }
}

fn access(ctx: &auth::AuthContext, id: &str, svc: &Svc) -> Result<(), ApiError> {
    require_write(ctx, id).map_err(|s| (s, "insufficient access".into()))?;
    shadow_write_forbidden(svc)
}
fn configured(svc: &Svc, id: &str) -> Result<OctopusSiteCfg, ApiError> {
    svc.snapshot()
        .sites
        .into_iter()
        .find(|s| s.id == id)
        .ok_or((StatusCode::NOT_FOUND, "not found".into()))?
        .octopus
        .ok_or((StatusCode::NOT_FOUND, "Octopus not configured".into()))
}
fn store_path(svc: &Svc) -> Result<std::path::PathBuf, ApiError> {
    svc.octopus_secrets_path().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Octopus secret store unavailable".into(),
    ))
}
fn save_key(svc: &Svc, id: &str, key: Option<&str>) -> Result<(), ApiError> {
    site_secrets::set_key(&store_path(svc)?, id, key).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save Octopus key".into(),
        )
    })
}
fn audit(ctx: &auth::AuthContext, id: &str, action: &str, result: &str) {
    tracing::info!(
        site = id,
        caller = ctx.identity.as_deref().unwrap_or("network"),
        action,
        result,
        "Octopus integration"
    );
}
fn commit(svc: &Svc, sites: Vec<Site>) -> Result<(), ApiError> {
    svc.commit_sites(sites).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save Octopus settings".into(),
        )
    })
}
fn invalid(reason: &str) -> ApiError {
    (StatusCode::BAD_REQUEST, reason.into())
}
fn valid_account(value: &str) -> bool {
    value.len() == 10
        && value.starts_with("A-")
        && value.as_bytes()[2..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(b))
}
fn identifiers(account: &str, mpan: &str) -> Result<(), ApiError> {
    if !valid_account(account) {
        return Err(invalid(
            "Account number must be A- followed by 8 uppercase hex digits",
        ));
    }
    validate_mpan(mpan)
}

fn validate_mpan(mpan: &str) -> Result<(), ApiError> {
    if mpan.len() != 13 || !mpan.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid("MPAN must be 13 digits"));
    }
    Ok(())
}
fn sane_key(key: &str) -> Result<&str, ApiError> {
    let key = key.trim();
    let suffix = key
        .strip_prefix("sk_live_")
        .or_else(|| key.strip_prefix("sk_test_"));
    if !(16..=256).contains(&key.len())
        || !suffix.is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(invalid("Expected an Octopus sk_live_ or sk_test_ API key"));
    }
    Ok(key)
}
async fn validate(
    runtime: &IntegrationRuntime,
    cfg: &OctopusSiteCfg,
    id: &str,
    key: &str,
) -> Result<(), ApiError> {
    {
        let mut all = runtime.attempts.lock().unwrap_or_else(|p| p.into_inner());
        let attempts = all.entry(id.into()).or_default();
        attempts.retain(|t| t.elapsed() < Duration::from_secs(3600));
        if attempts.len() >= 5 {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "Five validation attempts per hour; try again later".into(),
            ));
        }
        attempts.push(Instant::now());
    }
    let source = (runtime.factory)(cfg, key.into()).map_err(|_| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Octopus rejected this key".into(),
        )
    })?;
    match source.validate_account().await {
        Ok(true) => Ok(()),
        // Do not interpolate even identifiers here: environment references may be misconfigured.
        Ok(false) => Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Key valid but configured account not on it".into(),
        )),
        Err(_) => Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Octopus rejected this key".into(),
        )),
    }
}
fn display_identifier(value: &str, editor: bool) -> String {
    if editor {
        if value.starts_with("${") && value.ends_with('}') {
            "from server environment".into()
        } else {
            value.into()
        }
    } else {
        let resolved = resolve_secret(value);
        format!(
            "••••{}",
            resolved
                .chars()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>()
        )
    }
}

pub(super) async fn get_integration(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(events): State<FlexEvents>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_read(&ctx, &id).map_err(|s| (s, "not found".into()))?;
    let site = svc
        .snapshot()
        .sites
        .into_iter()
        .find(|s| s.id == id)
        .ok_or((StatusCode::NOT_FOUND, "not found".into()))?;
    let can_edit = ctx.can_write_site(&id);
    let health = events.integration_health(&id);
    let credits = events.credits_for_site(&id);
    let Some(cfg) = site.octopus else {
        return Ok(Json(
            serde_json::json!({"configured":false,"api_key":"missing","account_number":null,"supply_point":null,
            "auto_join":false,"dry_run":true,"include_dev_events":false,"poll_ms_effective":900000,
            "health":health,"credits":credits,"can_edit":can_edit,"timezone":"Europe/London"}),
        ));
    };
    let source = if site_secrets::stored_key(svc.octopus_secrets_path().as_deref(), &id).is_some() {
        "store"
    } else if !resolve_secret(&cfg.api_key).trim().is_empty() {
        "environment"
    } else {
        "missing"
    };
    Ok(Json(serde_json::json!({"configured":true,"api_key":source,
        "account_number":display_identifier(&cfg.account_number, can_edit),"supply_point":display_identifier(&cfg.supply_point, can_edit),
        "auto_join":cfg.auto_join,"dry_run":cfg.dry_run,"include_dev_events":cfg.include_dev_events,
        "poll_ms_effective":cfg.poll_ms.unwrap_or(900000).max(900000),"timezone":cfg.timezone,
        "health":health,"credits":credits,"can_edit":can_edit})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyInput {
    api_key: String,
}
pub(super) async fn put_key(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(runtime): State<Arc<IntegrationRuntime>>,
    input: Result<Json<KeyInput>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    access(&ctx, &id, &svc)?;
    let Json(input) = input.map_err(|_| invalid("Expected api_key only"))?;
    let key = sane_key(&input.api_key)?;
    let _guard = runtime.edits.lock().await;
    let cfg = configured(&svc, &id)?;
    store_path(&svc)?;
    if let Err(error) = validate(&runtime, &cfg, &id, key).await {
        audit(&ctx, &id, "api_key set", "rejected");
        return Err(error);
    }
    save_key(&svc, &id, Some(key))?;
    svc.refresh_octopus_credentials(&id);
    audit(&ctx, &id, "api_key set", "ok");
    Ok(Json(serde_json::json!({"saved":true})))
}
pub(super) async fn delete_key(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(runtime): State<Arc<IntegrationRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    access(&ctx, &id, &svc)?;
    let _guard = runtime.edits.lock().await;
    configured(&svc, &id)?;
    save_key(&svc, &id, None)?;
    svc.refresh_octopus_credentials(&id);
    audit(&ctx, &id, "api_key cleared", "ok");
    Ok(Json(serde_json::json!({"saved":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SettingsInput {
    include_dev_events: Option<bool>,
    poll_ms: Option<u64>,
    account_number: Option<String>,
    supply_point: Option<String>,
}
pub(super) async fn put_settings(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(runtime): State<Arc<IntegrationRuntime>>,
    input: Result<Json<SettingsInput>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    access(&ctx, &id, &svc)?;
    let Json(input) = input.map_err(|_| invalid("Invalid Octopus settings"))?;
    if input
        .poll_ms
        .is_some_and(|ms| !(900000..=86400000).contains(&ms))
    {
        return Err(invalid("Polling must be between 15 minutes and 24 hours"));
    }
    if input
        .account_number
        .as_deref()
        .is_some_and(|a| !valid_account(a))
    {
        return Err(invalid("Invalid account number"));
    }
    if let Some(mpan) = &input.supply_point {
        validate_mpan(mpan)?;
    }
    let _guard = runtime.edits.lock().await;
    let mut cfg = svc.snapshot();
    let policy = cfg
        .sites
        .iter_mut()
        .find(|s| s.id == id)
        .and_then(|s| s.octopus.as_mut())
        .ok_or((StatusCode::NOT_FOUND, "Octopus not configured".into()))?;
    let mut fields = Vec::new();
    if let Some(v) = input.include_dev_events {
        policy.include_dev_events = v;
        fields.push("include_dev_events");
    }
    if let Some(v) = input.poll_ms {
        policy.poll_ms = Some(v);
        fields.push("poll_ms");
    }
    if let Some(v) = input.account_number {
        policy.account_number = v;
        fields.push("account_number");
    }
    if let Some(v) = input.supply_point {
        policy.supply_point = v;
        fields.push("supply_point");
    }
    commit(&svc, cfg.sites)?;
    audit(&ctx, &id, &format!("settings {}", fields.join(",")), "ok");
    Ok(Json(serde_json::json!({"saved":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetupInput {
    api_key: String,
    account_number: String,
    supply_point: String,
}
pub(super) async fn setup(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(runtime): State<Arc<IntegrationRuntime>>,
    input: Result<Json<SetupInput>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    access(&ctx, &id, &svc)?;
    let Json(input) = input.map_err(|_| invalid("Expected API key, account number and MPAN"))?;
    let key = sane_key(&input.api_key)?;
    identifiers(&input.account_number, &input.supply_point)?;
    let _guard = runtime.edits.lock().await;
    let mut cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or((StatusCode::NOT_FOUND, "not found".into()))?;
    if site.octopus.is_some() {
        return Err((StatusCode::CONFLICT, "Octopus already configured".into()));
    }
    if site.energy_provider.is_some() {
        return Err((StatusCode::CONFLICT, "An energy provider is already configured".into()));
    }
    let policy = OctopusSiteCfg {
        api_key: String::new(),
        account_number: input.account_number,
        supply_point: input.supply_point,
        ..Default::default()
    };
    if let Err(error) = validate(&runtime, &policy, &id, key).await {
        audit(&ctx, &id, "api_key set", "rejected");
        return Err(error);
    }
    let path = store_path(&svc)?;
    let previous = site_secrets::stored_key(Some(&path), &id);
    save_key(&svc, &id, Some(key))?;
    site.octopus = Some(policy);
    if let Err(error) = commit(&svc, cfg.sites) {
        let _ = site_secrets::set_key(&path, &id, previous.as_deref());
        return Err(error);
    }
    audit(&ctx, &id, "api_key set", "ok");
    Ok(Json(
        serde_json::json!({"saved":true,"restart_required":false}),
    ))
}
pub(super) async fn disconnect(
    Extension(ctx): Extension<auth::AuthContext>,
    Path(id): Path<String>,
    State(svc): State<Svc>,
    State(runtime): State<Arc<IntegrationRuntime>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    access(&ctx, &id, &svc)?;
    let _guard = runtime.edits.lock().await;
    let mut cfg = svc.snapshot();
    let site = cfg
        .sites
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or((StatusCode::NOT_FOUND, "not found".into()))?;
    let path = store_path(&svc)?;
    let previous = site_secrets::stored_key(Some(&path), &id);
    save_key(&svc, &id, None)?;
    site.octopus = None;
    if let Err(error) = commit(&svc, cfg.sites) {
        let _ = site_secrets::set_key(&path, &id, previous.as_deref());
        return Err(error);
    }
    audit(&ctx, &id, "api_key cleared", "ok");
    Ok(Json(
        serde_json::json!({"saved":true,"restart_required":false}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn validation_limit_is_per_site_and_expires_after_an_hour() {
        let runtime = IntegrationRuntime::default();
        runtime
            .attempts
            .lock()
            .unwrap()
            .insert("a".into(), vec![Instant::now(); 5]);
        let cfg = OctopusSiteCfg::default();
        assert_eq!(
            validate(&runtime, &cfg, "a", concat!("sk_live_", "FAKE000000000011"))
                .await
                .unwrap_err()
                .0,
            StatusCode::TOO_MANY_REQUESTS
        );
        runtime.attempts.lock().unwrap().insert(
            "a".into(),
            vec![Instant::now() - Duration::from_secs(3601); 5],
        );
        // This local factory rejects before any transport can run.
        let mut runtime = runtime;
        runtime.factory = Arc::new(|_, _| Err("rejected".into()));
        assert_eq!(
            validate(&runtime, &cfg, "a", concat!("sk_live_", "FAKE000000000011"))
                .await
                .unwrap_err()
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(runtime.attempts.lock().unwrap()["a"].len(), 1);
        assert_eq!(
            validate(&runtime, &cfg, "b", concat!("sk_live_", "FAKE000000000011"))
                .await
                .unwrap_err()
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(runtime.attempts.lock().unwrap()["b"].len(), 1);
    }
}
