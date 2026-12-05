//! Octopus Energy GraphQL adapter for Free Electricity and Saving Sessions.
use crate::domain::{resolve_secret, FlexCapacityStatus, FlexEvent, FlexEventKind, OctopusSiteCfg};
use crate::ports::{FlexEventSource, FlexMutationError, OctopusCredits};
use chrono::DateTime;
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PUBLIC_GRAPHQL_URL: &str = "https://api.octopus.energy/v1/graphql/";
const BACKEND_GRAPHQL_URL: &str = "https://api.backend.octopus.energy/v1/graphql/";
/// Required: the backend host rejects a `User-Agent`-less request with a 403.
const HTTP_USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const TOKEN_LIFETIME: Duration = Duration::from_secs(60 * 60);
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(5 * 60);
/// **Unverified.** Octopus does not document the header format, and probing with a
/// bogus token cannot settle it: bare and `Bearer ` both answer the same
/// `KT-CT-1143 "not a valid credential"`, because the token is invalid either way.
/// The Octopus backend GraphQL API accepts the raw Kraken JWT as authorization.
const AUTHORIZATION_PREFIX: &str = "";
const AUTH_MUTATION: &str = r#"
mutation($apiKey: String!) {
  obtainKrakenToken(input: {APIKey: $apiKey}) { token refreshToken payload }
}"#;

const FREE_EVENTS_QUERY_TEMPLATE: &str = r#"
query($acc: String!, $mpan: String!, $campaign: String!) {
  freeEvents: __FREE_EVENTS_OPERATION__(
    accountNumber: $acc,
    supplyPointIdentifier: $mpan,
    campaignSlug: $campaign,
    first: 10
  ) {
    edges { node { name code startAt endAt isEventParticipant } }
  }
}"#;

const SAVING_EVENTS_QUERY_TEMPLATE: &str = r#"
query($acc: String!) {
  savingSessions: __SAVING_SESSIONS_OPERATION__ {
    account(accountNumber: $acc) { tokenBalance joinedEvents { eventId } }
    events {
      id code startAt endAt status rewardPerKwhInOctoPoints eventType capacityStatus devEvent
    }
  }
}"#;

const JOIN_EVENT_MUTATION_TEMPLATE: &str = r#"
mutation($acc: String!, $code: String!) {
  joinSavingSessionsEvent: __JOIN_EVENT_OPERATION__(input: {accountNumber: $acc, eventCode: $code}) {
    joinedEventCodes
    joinedEvent { eventId eventStatus }
  }
}"#;

const BOOK_WEEKEND_HAPPY_HOUR_MUTATION_TEMPLATE: &str = r#"
mutation($acc: String!, $code: String!) {
  bookSavingSessionsWeekendHappyHourEvent: __BOOK_WEEKEND_HAPPY_HOUR_OPERATION__(
    input: {accountNumber: $acc, eventCode: $code}
  ) {
    bookedEvent { eventId eventStatus }
  }
}"#;

/// Used only to verify a mutation that the API reported as failed. `eventId`
/// and `joinedEvents.eventId` are both GraphQL `Int`s, so the decoded values
/// must remain `i64` rather than event-code strings.
const SAVING_EVENT_MEMBERSHIP_QUERY_TEMPLATE: &str = r#"
query($acc: String!) {
  savingSessions: __SAVING_SESSIONS_OPERATION__ {
    account(accountNumber: $acc) { joinedEvents { eventId } }
    events { id code }
  }
}"#;

#[cfg(test)]
type TestResponses = Mutex<std::collections::VecDeque<Result<String, String>>>;

pub struct OctopusClient {
    cost_sessions: Mutex<Vec<crate::domain::cost::CostEvent>>,
    client: Client,
    api_key: String,
    account_number: String,
    supply_point: String,
    include_dev_events: bool,
    free_electricity_campaign_slug: String,
    free_electricity_events_operation: String,
    saving_sessions_operation: String,
    join_saving_sessions_event_operation: String,
    book_saving_sessions_weekend_happy_hour_event_operation: String,
    token: Mutex<Option<CachedToken>>,
    credits: Mutex<Option<OctopusCredits>>,
    shadow: bool,
    health: Mutex<crate::ports::OctopusHealth>,
    poll_ms: i64,
    weekly_booking_limit: u32,
    #[cfg(test)]
    test_responses: Option<TestResponses>,
    #[cfg(test)]
    test_requests: Option<std::sync::Arc<Mutex<Vec<Value>>>>,
}

struct CachedToken {
    value: String,
    expires_at: Instant,
}

impl OctopusClient {
    pub fn from_config(site: &OctopusSiteCfg) -> Result<Self, String> {
        Self::from_config_in_mode(site, crate::ports::InstanceMode::from_env().is_shadow())
    }

    fn from_config_in_mode(site: &OctopusSiteCfg, shadow: bool) -> Result<Self, String> {
        Self::from_config_with_key_in_mode(site, None, shadow)
    }

    pub fn from_config_with_key(site: &OctopusSiteCfg, key: Option<String>) -> Result<Self, String> {
        match key {
            Some(key) => Self::from_config_with_key_in_mode(site, Some(key), crate::ports::InstanceMode::from_env().is_shadow()),
            None => Self::from_config(site),
        }
    }

    fn from_config_with_key_in_mode(site: &OctopusSiteCfg, key: Option<String>, shadow: bool) -> Result<Self, String> {
        site.validate()?;
        let api_key = key.unwrap_or_else(|| resolve_secret(&site.api_key));
        if api_key.is_empty() {
            return Err("Octopus API-key reference is unset or empty".into());
        }
        let account_number = resolve_secret(&site.account_number);
        if account_number.trim().is_empty() {
            return Err("Octopus account_number reference is unset or empty".into());
        }
        let supply_point = resolve_secret(&site.supply_point);
        if supply_point.trim().is_empty() {
            return Err("Octopus supply_point (MPAN) reference is unset or empty".into());
        }
        // `api.backend.octopus.energy` answers **403 with an HTML body** to a
        // request carrying no `User-Agent`, and reqwest sends none by default.
        // The public host does not care, which is why curl and urllib both
        // succeeded while the deployed service failed. Verified by testing the
        // four host/UA combinations directly.
        let client = Client::builder()
            .https_only(true)
            .user_agent(HTTP_USER_AGENT)
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            cost_sessions: Mutex::default(),
            client,
            api_key,
            account_number,
            supply_point,
            include_dev_events: site.include_dev_events,
            free_electricity_campaign_slug: site.free_electricity_campaign_slug.clone(),
            free_electricity_events_operation: site.free_electricity_events_operation.clone(),
            saving_sessions_operation: site.saving_sessions_operation.clone(),
            join_saving_sessions_event_operation: site
                .join_saving_sessions_event_operation
                .clone(),
            book_saving_sessions_weekend_happy_hour_event_operation: site
                .book_saving_sessions_weekend_happy_hour_event_operation
                .clone(),
            token: Mutex::new(None),
            credits: Mutex::new(None),
            shadow,
            health: Mutex::default(),
            weekly_booking_limit: site.max_happy_hours_per_weekend,
            poll_ms: site.poll_ms.unwrap_or(900_000).max(900_000).min(i64::MAX as u64) as i64,
            #[cfg(test)]
            test_responses: None,
            #[cfg(test)]
            test_requests: None,
        })
    }

    /// Sanitize at the public adapter boundary, including transport, decoding,
    /// mutation and membership-recheck failures. Never alter successful data.
    fn scrub_error(&self, mut error: String) -> String {
        for (identifier, marker) in [
            (self.api_key.as_str(), "<key>"),
            (self.account_number.as_str(), "<account>"),
            (self.supply_point.as_str(), "<mpan>"),
        ] {
            if !identifier.is_empty() {
                error = error.replace(identifier, marker);
            }
        }
        error
    }

    fn scrub_mutation_error(&self, error: FlexMutationError) -> FlexMutationError {
        FlexMutationError {
            error_code: error.error_code.map(|code| self.scrub_error(code)),
            message: self.scrub_error(error.message),
        }
    }

    async fn token(&self) -> Result<String, String> {
        if let Some(token) = self.cached_token() {
            return Ok(token);
        }

        // Authentication happens on the **public** host only. The backend host
        // answers `Cannot query field 'obtainKrakenToken' on type 'Mutation'` —
        // it has no auth mutation at all. The token minted here is then accepted
        // by both hosts.
        let body = self
            .post_graphql(
                PUBLIC_GRAPHQL_URL,
                AUTH_MUTATION,
                json!({ "apiKey": self.api_key }),
                None,
            )
            .await?;
        let data: AuthData = decode_graphql(&body)?;
        if data.obtain_kraken_token.token.is_empty() {
            return Err("Octopus authentication returned an empty token".into());
        }
        let expires_at = token_expiry(&data.obtain_kraken_token.payload)
            .unwrap_or_else(|| Instant::now() + TOKEN_LIFETIME);
        let token = data.obtain_kraken_token.token;
        let mut cached = self
            .token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(current) = cached.as_ref().filter(|current| token_is_fresh(current)) {
            return Ok(current.value.clone());
        }
        *cached = Some(CachedToken {
            value: token.clone(),
            expires_at,
        });
        Ok(token)
    }

    fn cached_token(&self) -> Option<String> {
        self.token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|token| token_is_fresh(token))
            .map(|token| token.value.clone())
    }

    async fn post_graphql(
        &self,
        url: &str,
        query: &str,
        variables: Value,
        token: Option<&str>,
    ) -> Result<String, String> {
        #[cfg(test)]
        if let Some(responses) = &self.test_responses {
            if let Some(requests) = &self.test_requests { requests.lock().unwrap().push(variables); }
            return responses.lock().unwrap().pop_front().expect("offline response supplied");
        }
        let mut request = self
            .client
            .post(url)
            .json(&json!({ "query": query, "variables": variables }));
        if let Some(token) = token {
            request = request.header("Authorization", format!("{AUTHORIZATION_PREFIX}{token}"));
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        let status = response.status();
        let body = response.text().await.map_err(|error| error.to_string())?;
        if !status.is_success() {
            return Err(format!("Octopus GraphQL {status}: {body}"));
        }
        Ok(body)
    }

    async fn saving_event_is_joined(&self, token: &str, event_code: &str) -> Result<bool, String> {
        let query = SAVING_EVENT_MEMBERSHIP_QUERY_TEMPLATE.replace(
            "__SAVING_SESSIONS_OPERATION__",
            &self.saving_sessions_operation,
        );
        let body = self
            .post_graphql(
                BACKEND_GRAPHQL_URL,
                &query,
                json!({ "acc": self.account_number }),
                Some(token),
            )
            .await?;
        decode_saving_event_membership(&body, event_code)
    }

    async fn settle_saving_session_mutation(
        &self,
        mutation: Result<(), FlexMutationError>,
        token: &str,
        event_code: &str,
    ) -> Result<(), FlexMutationError> {
        if mutation.is_ok() {
            return mutation;
        }
        let membership = self.saving_event_is_joined(token, event_code).await;
        settle_saving_session_mutation(mutation, membership)
    }

    #[cfg(test)]
    fn shadow_for_test() -> Self {
        Self {
            cost_sessions: Mutex::default(),
            client: Client::new(), api_key: String::new(), account_number: String::new(), supply_point: String::new(),
            include_dev_events: false, free_electricity_campaign_slug: String::new(),
            free_electricity_events_operation: String::new(), saving_sessions_operation: String::new(),
            join_saving_sessions_event_operation: String::new(), book_saving_sessions_weekend_happy_hour_event_operation: String::new(),
            token: Mutex::new(None), credits: Mutex::new(None), shadow: true, test_responses: None, test_requests: None,
            health: Mutex::default(), poll_ms: 900_000, weekly_booking_limit: 2,
        }
    }
}

pub fn validate_provider(settings: &toml::Value, policy: &crate::domain::FlexPolicy) -> anyhow::Result<()> {
    let mut config: OctopusSiteCfg = settings.clone().try_into()?;
    config.policy = policy.clone();
    config.validate().map_err(anyhow::Error::msg)
}

pub fn build_provider(
    settings: &toml::Value,
    context: super::registry::EnergyProviderContext<'_>,
) -> anyhow::Result<Arc<dyn FlexEventSource>> {
    let mut config: OctopusSiteCfg = settings.clone().try_into()?;
    config.policy = context.policy.clone();
    Ok(Arc::new(OctopusClient::from_config_with_key(&config, context.stored_key)
        .map_err(anyhow::Error::msg)?))
}

#[async_trait::async_trait]
impl FlexEventSource for OctopusClient {
    fn capabilities(&self) -> crate::ports::ProviderCapabilities {
        crate::ports::ProviderCapabilities {
            requires_join: true,
            supports_booking: true,
            has_credits: true,
            has_tariffs: true,
            weekly_booking_limit: Some(self.weekly_booking_limit),
        }
    }


    fn cost_events(&self) -> Vec<crate::domain::cost::CostEvent> { self.cost_sessions.lock().unwrap_or_else(|p| p.into_inner()).clone() }
    async fn cost_inputs(&self, from: i64, to: i64, meter_from: i64) -> Result<super::cost_octopus::CostInputs,String> {
        let http = super::cost_octopus::OctopusCostHttp { client: &self.client, key: &self.api_key };
        let result = super::cost_octopus::fetch_inputs(&http, &self.account_number, &self.supply_point, from, to, meter_from).await;
        if result.is_err() {
            let now = chrono::Utc::now().timestamp_millis();
            let mut health = self.health.lock().unwrap_or_else(|p| p.into_inner());
            health.last_error_ms = Some(now);
            health.last_error = Some("cost_data".into());
            health.consecutive_failures = health.consecutive_failures.saturating_add(1);
        }
        result
    }
    fn next_poll_at(&self, stamp: i64) { self.health.lock().unwrap_or_else(|p| p.into_inner()).next_poll_ms = Some(stamp); }
    fn integration_health(&self) -> crate::ports::OctopusHealth {
        self.health.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
    async fn validate_account(&self) -> Result<bool, String> {
        // A fresh candidate client obtains its own token; no mutations occur.
        let token = self.token().await.map_err(|_| "Octopus rejected this key".to_string())?;
        let body = self.post_graphql(PUBLIC_GRAPHQL_URL,
            "query($acc: String!) { account(accountNumber: $acc) { number } }",
            json!({ "acc": self.account_number }), Some(&token)).await
            .map_err(|_| "Octopus rejected this key".to_string())?;
        let data: Value = decode_graphql(&body).map_err(|_| "Octopus rejected this key".to_string())?;
        Ok(data.get("account").and_then(|a| a.get("number")).and_then(Value::as_str) == Some(self.account_number.as_str()))
    }

    async fn events(&self) -> Result<Vec<FlexEvent>, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
        self.health.lock().unwrap_or_else(|p| p.into_inner()).last_error = None;
        let result = self.fetch_events().await.map_err(|error| self.scrub_error(error));
        if let Ok(events) = &result {
            let mut sessions = self.cost_sessions.lock().unwrap_or_else(|p| p.into_inner());
            for e in events.iter().filter(|e| e.joined && e.kind.participation() == crate::domain::FlexParticipation::Join) {
                let observed = crate::domain::cost::CostEvent { start_ms:e.start_ms,end_ms:e.end_ms,happy_hour:false,joined:true,confirmed:false,cancelled:false };
                if !sessions.contains(&observed) { sessions.push(observed); }
            }
        }
        let mut health = self.health.lock().unwrap_or_else(|p| p.into_inner());
        health.last_poll_ms = Some(now);
        health.next_poll_ms = Some(now.saturating_add(self.poll_ms));
        let error = result.as_ref().err().map(|e| error_category(e).to_string()).or_else(|| health.last_error.clone());
        if let Some(error) = error {
            health.last_error_ms = Some(now); health.last_error = Some(error);
            health.consecutive_failures = health.consecutive_failures.saturating_add(1);
        } else {
            health.last_ok_ms = Some(now); health.last_error = None; health.consecutive_failures = 0;
        }
        drop(health);
        if result.is_err() {
            *self.credits.lock().unwrap_or_else(|p| p.into_inner()) = None;
        }
        result
    }

    fn credits(&self) -> Option<OctopusCredits> {
        self.credits.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    async fn join(&self, event_code: &str) -> Result<(), FlexMutationError> {
        self.join_event(event_code).await.map_err(|error| self.scrub_mutation_error(error))
    }

    async fn book(&self, event_code: &str) -> Result<(), FlexMutationError> {
        let checked_credits = self.credits();
        let result = self.book_event(event_code).await.map_err(|error| self.scrub_mutation_error(error));
        if result.as_ref().is_err_and(|error|
            matches!(error.error_code.as_deref(), Some("OE-1310" | "OE-1308"))) {
            // These are explicit refusals, so this attempt spent no tokens.
            // Preserve the dated account snapshot rather than blanking a real
            // zero balance. Successful or uncertain outcomes stay invalidated.
            *self.credits.lock().unwrap_or_else(|p| p.into_inner()) = checked_credits;
        }
        result
    }
}

impl OctopusClient {
    async fn fetch_events(&self) -> Result<Vec<FlexEvent>, String> {
        let token = self.token().await?;
        let free_query = FREE_EVENTS_QUERY_TEMPLATE.replace(
            "__FREE_EVENTS_OPERATION__",
            &self.free_electricity_events_operation,
        );
        let saving_query = SAVING_EVENTS_QUERY_TEMPLATE.replace(
            "__SAVING_SESSIONS_OPERATION__",
            &self.saving_sessions_operation,
        );
        let free_request = self.post_graphql(
            PUBLIC_GRAPHQL_URL,
            &free_query,
            json!({
                "acc": self.account_number,
                "mpan": self.supply_point,
                "campaign": self.free_electricity_campaign_slug,
            }),
            Some(&token),
        );
        let saving_request = self.post_graphql(
            BACKEND_GRAPHQL_URL,
            &saving_query,
            json!({ "acc": self.account_number }),
            Some(&token),
        );
        let (free_result, saving_result) = tokio::join!(free_request, saving_request);
        // A partial Saving Sessions failure must not leave an older account
        // balance looking current just because the Free Electricity call worked.
        let credits = saving_result.as_ref().ok()
            .and_then(|body| decode_graphql::<SavingEventsData>(body).ok())
            .and_then(|data| data.saving_sessions.account.token_balance)
            .map(|token_balance| OctopusCredits {
                token_balance,
                updated_at_ms: SystemTime::now().duration_since(UNIX_EPOCH)
                    .unwrap_or_default().as_millis() as i64,
            });
        *self.credits.lock().unwrap_or_else(|p| p.into_inner()) = credits;
        collect_event_sources(free_result, saving_result, self.include_dev_events, |error| {
            self.health.lock().unwrap_or_else(|p| p.into_inner()).last_error = Some(error_category(&error).into());
            self.scrub_error(error)
        })
    }

    async fn join_event(&self, event_code: &str) -> Result<(), FlexMutationError> {
        if self.shadow { return Err(shadow_mutation_refused("join", event_code)); }
        let token = self.token().await.map_err(transient_mutation_error)?;
        let join_mutation = JOIN_EVENT_MUTATION_TEMPLATE.replace(
            "__JOIN_EVENT_OPERATION__",
            &self.join_saving_sessions_event_operation,
        );
        let body = self
            .post_graphql(
                BACKEND_GRAPHQL_URL,
                &join_mutation,
                json!({ "acc": self.account_number, "code": event_code }),
                Some(&token),
            )
            .await
            .map_err(transient_mutation_error)?;
        self.settle_saving_session_mutation(decode_join(&body), &token, event_code)
            .await
    }

    async fn book_event(&self, event_code: &str) -> Result<(), FlexMutationError> {
        if self.shadow { return Err(shadow_mutation_refused("book", event_code)); }
        let token = self.token().await.map_err(transient_mutation_error)?;
        let booking_mutation = BOOK_WEEKEND_HAPPY_HOUR_MUTATION_TEMPLATE.replace(
            "__BOOK_WEEKEND_HAPPY_HOUR_OPERATION__",
            &self.book_saving_sessions_weekend_happy_hour_event_operation,
        );
        // A booking can spend tokens even when its response is lost. Hide the
        // pre-booking balance until the next ordinary account poll confirms it.
        *self.credits.lock().unwrap_or_else(|p| p.into_inner()) = None;
        let body = self
            .post_graphql(
                BACKEND_GRAPHQL_URL,
                &booking_mutation,
                json!({ "acc": self.account_number, "code": event_code }),
                Some(&token),
            )
            .await
            .map_err(transient_mutation_error)?;
        self.settle_saving_session_mutation(decode_booking(&body), &token, event_code)
            .await
    }
}

fn shadow_mutation_refused(operation: &str, event_code: &str) -> FlexMutationError {
    FlexMutationError {
        error_code: Some("SHADOW_WRITE_REFUSED".into()),
        message: format!("shadow Octopus {operation} refused before request for {event_code}"),
    }
}

fn token_is_fresh(token: &CachedToken) -> bool {
    Instant::now()
        .checked_add(TOKEN_REFRESH_MARGIN)
        .is_some_and(|refresh_at| refresh_at < token.expires_at)
}

fn token_expiry(payload: &Value) -> Option<Instant> {
    let parsed;
    let payload = match payload {
        Value::String(value) => {
            parsed = serde_json::from_str(value).ok()?;
            &parsed
        }
        value => value,
    };
    let expiry_epoch_s = payload.get("exp")?.as_u64()?;
    let now_epoch_s = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Instant::now().checked_add(Duration::from_secs(
        expiry_epoch_s.saturating_sub(now_epoch_s),
    ))
}

#[derive(Deserialize)]
struct GraphQlEnvelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

#[derive(Deserialize)]
struct GraphQlError {
    message: String,
    extensions: Option<GraphQlErrorExtensions>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlErrorExtensions {
    error_code: Option<String>,
    reason: Option<String>,
}

fn format_graphql_error(error: GraphQlError) -> String {
    let mut details = Vec::new();
    if let Some(extensions) = error.extensions {
        if let Some(code) = extensions.error_code {
            details.push(format!("errorCode: {code}"));
        }
        if let Some(reason) = extensions.reason {
            details.push(format!("reason: {reason}"));
        }
    }
    if details.is_empty() {
        error.message
    } else {
        format!("{} ({})", error.message, details.join("; "))
    }
}

fn mutation_graphql_error(error: GraphQlError) -> FlexMutationError {
    let error_code = error
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.error_code.clone());
    FlexMutationError {
        error_code,
        // `message` is the server's text, unchanged. The separate code is the
        // only field the caller may use for refusal policy; `reason` prose has
        // proved unreliable in real responses.
        message: error.message,
    }
}

fn transient_mutation_error(message: String) -> FlexMutationError {
    FlexMutationError {
        error_code: None,
        message,
    }
}

fn decode_graphql<T: DeserializeOwned>(body: &str) -> Result<T, String> {
    let envelope: GraphQlEnvelope<T> =
        serde_json::from_str(body).map_err(|error| format!("invalid Octopus response: {error}"))?;
    if !envelope.errors.is_empty() {
        return Err(format!(
            "Octopus GraphQL error: {}",
            envelope
                .errors
                .into_iter()
                .map(format_graphql_error)
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    envelope
        .data
        .ok_or_else(|| "Octopus GraphQL response contained no data".into())
}

/// Mutations must retain an Octopus `extensions.errorCode`: it distinguishes a
/// deliberate account refusal from an intermittent transport or response error.
fn decode_mutation_graphql<T: DeserializeOwned>(body: &str) -> Result<T, FlexMutationError> {
    let envelope: GraphQlEnvelope<T> = serde_json::from_str(body)
        .map_err(|error| transient_mutation_error(format!("invalid Octopus response: {error}")))?;
    if let Some(error) = envelope.errors.into_iter().next() {
        return Err(mutation_graphql_error(error));
    }
    envelope.data.ok_or_else(|| {
        transient_mutation_error("Octopus GraphQL response contained no data".into())
    })
}

#[derive(Deserialize)]
struct AuthData {
    #[serde(rename = "obtainKrakenToken")]
    obtain_kraken_token: AuthToken,
}

#[derive(Deserialize)]
struct AuthToken {
    token: String,
    payload: Value,
}

#[derive(Deserialize)]
struct FreeEventsData {
    #[serde(rename = "freeEvents")]
    events: FreeEventsConnection,
}

#[derive(Deserialize)]
struct FreeEventsConnection {
    edges: Vec<FreeEventEdge>,
}

#[derive(Deserialize)]
struct FreeEventEdge {
    node: FreeEventNode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FreeEventNode {
    name: String,
    code: String,
    start_at: String,
    end_at: String,
    is_event_participant: bool,
}

fn decode_free_events(body: &str) -> Result<Vec<FlexEvent>, String> {
    let data: FreeEventsData = decode_graphql(body)?;
    data.events
        .edges
        .into_iter()
        .map(|edge| {
            let node = edge.node;
            Ok(FlexEvent {
                code: node.code,
                name: node.name,
                start_ms: parse_datetime_ms(&node.start_at)?,
                end_ms: parse_datetime_ms(&node.end_at)?,
                kind: FlexEventKind::FreeElectricity,
                joined: node.is_event_participant,
                provider: "octopus".into(),
                upstream_confirmed: true,
                octopus_confirmed: node.is_event_participant,
                capacity_status: FlexCapacityStatus::Unknown,
                reward_points_per_kwh: None,
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct SavingEventsData {
    #[serde(rename = "savingSessions")]
    saving_sessions: SavingSessions,
}

#[derive(Deserialize)]
struct SavingSessions {
    account: SavingAccount,
    events: Vec<SavingEvent>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavingAccount {
    #[serde(default)]
    token_balance: Option<u32>,
    #[serde(default)]
    joined_events: Option<Vec<JoinedEvent>>,
}

/// `eventId` is a GraphQL `Int`, not a string — the live account returns e.g.
/// `4911`. Typing it as `String` made every saving-session poll fail to decode,
/// and the fixture hid it by using a quoted id the API never sends.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JoinedEvent {
    event_id: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavingEvent {
    /// The query selects `status` (`UPCOMING`, `ONGOING` or `DONE`).
    /// Also an `Int`. Matched against `JoinedEvent::event_id`; `code` is a
    /// separate human-readable string and the two are not interchangeable.
    id: i64,
    code: String,
    start_at: String,
    end_at: String,
    reward_per_kwh_in_octo_points: Option<i64>,
    event_type: SavingEventType,
    #[serde(default)]
    capacity_status: Option<SavingCapacityStatus>,
    dev_event: bool,
}

/// Flow directions from the Octopus Saving Sessions schema.
enum SavingEventType {
    TurnDown,
    TurnUp,
    WeekendHappyHour,
    Unknown(String),
}

impl<'de> Deserialize<'de> for SavingEventType {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "TURN_DOWN" => Self::TurnDown,
            "TURN_UP" => Self::TurnUp,
            "WEEKEND_HAPPY_HOUR" => Self::WeekendHappyHour,
            _ => Self::Unknown(value),
        })
    }
}

/// The Saving Sessions API permits a null `capacityStatus`.
#[derive(Default, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum SavingCapacityStatus {
    Available,
    Low,
    Full,
    #[default]
    #[serde(other)]
    Unknown,
}

impl From<SavingCapacityStatus> for FlexCapacityStatus {
    fn from(value: SavingCapacityStatus) -> Self {
        match value {
            SavingCapacityStatus::Available => Self::Available,
            SavingCapacityStatus::Low => Self::Low,
            SavingCapacityStatus::Full => Self::Full,
            SavingCapacityStatus::Unknown => Self::Unknown,
        }
    }
}

fn decode_saving_events(body: &str, include_dev_events: bool) -> Result<Vec<FlexEvent>, String> {
    let data: SavingEventsData = decode_graphql(body)?;
    let joined: HashSet<i64> = data
        .saving_sessions
        .account
        .joined_events
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|event| event.event_id)
        .collect();
    data.saving_sessions
        .events
        .into_iter()
        .filter(|event| include_dev_events || !event.dev_event)
        .filter_map(|event| {
            let kind = match &event.event_type {
                SavingEventType::TurnDown => FlexEventKind::SavingSessionTurnDown,
                SavingEventType::TurnUp => FlexEventKind::SavingSessionTurnUp,
                SavingEventType::WeekendHappyHour => FlexEventKind::WeekendHappyHour,
                SavingEventType::Unknown(event_type) => {
                    tracing::warn!(
                        event_code = %event.code,
                        event_type = %event_type,
                        "Skipping Saving Sessions event with unrecognised event type"
                    );
                    return None;
                }
            };
            Some((event, kind))
        })
        .map(|(event, kind)| {
            Ok(FlexEvent {
                joined: joined.contains(&event.id),
                provider: "octopus".into(),
                upstream_confirmed: joined.contains(&event.id),
                octopus_confirmed: joined.contains(&event.id),
                name: event.code.clone(),
                code: event.code,
                start_ms: parse_datetime_ms(&event.start_at)?,
                end_ms: parse_datetime_ms(&event.end_at)?,
                kind,
                capacity_status: event.capacity_status.map(Into::into).unwrap_or_default(),
                reward_points_per_kwh: event.reward_per_kwh_in_octo_points,
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct JoinData {
    #[serde(rename = "joinSavingSessionsEvent")]
    join: Option<Value>,
}

fn decode_join(body: &str) -> Result<(), FlexMutationError> {
    let data: JoinData = decode_mutation_graphql(body)?;
    data.join
        .map(|_| ())
        .ok_or_else(|| transient_mutation_error("Octopus join returned a null payload".into()))
}

#[derive(Deserialize)]
struct BookingData {
    #[serde(rename = "bookSavingSessionsWeekendHappyHourEvent")]
    booking: Option<Value>,
}

fn decode_booking(body: &str) -> Result<(), FlexMutationError> {
    let data: BookingData = decode_mutation_graphql(body)?;
    data.booking.map(|_| ()).ok_or_else(|| {
        transient_mutation_error(
            "Octopus Weekend Happy Hour booking returned a null payload".into(),
        )
    })
}

#[derive(Deserialize)]
struct SavingEventMembershipData {
    #[serde(rename = "savingSessions")]
    saving_sessions: SavingEventMembership,
}

#[derive(Deserialize)]
struct SavingEventMembership {
    account: SavingAccount,
    events: Vec<SavingEventMembershipEvent>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavingEventMembershipEvent {
    id: i64,
    code: String,
}

fn decode_saving_event_membership(body: &str, event_code: &str) -> Result<bool, String> {
    let data: SavingEventMembershipData = decode_graphql(body)?;
    let event_id = data
        .saving_sessions
        .events
        .iter()
        .find(|event| event.code == event_code)
        .map(|event| event.id)
        .ok_or_else(|| {
            format!("Saving Sessions membership re-check did not return {event_code}")
        })?;
    Ok(data
        .saving_sessions
        .account
        .joined_events
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|event| event.event_id == event_id))
}

/// A failed mutation is idempotently successful only when a fresh account
/// membership read confirms the event's numeric id is joined. The historical
/// `KT-GB-5117` code is deliberately not trusted: it came from a fixture, not
/// a confirmed live API response.
fn settle_saving_session_mutation(
    mutation: Result<(), FlexMutationError>,
    membership: Result<bool, String>,
) -> Result<(), FlexMutationError> {
    match mutation {
        Ok(()) => Ok(()),
        Err(_) if matches!(&membership, Ok(true)) => Ok(()),
        Err(error) => match membership {
            Ok(false) => Err(error),
            Ok(true) => unreachable!("matched above"),
            Err(membership_error) => {
                let message = format!(
                    "{error}; Saving Sessions membership re-check failed: {membership_error}"
                );
                Err(FlexMutationError {
                    error_code: error.error_code,
                    message,
                })
            }
        },
    }
}

fn parse_datetime_ms(value: &str) -> Result<i64, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.timestamp_millis())
        .map_err(|error| format!("invalid Octopus date-time {value:?}: {error}"))
}

fn collect_event_sources(
    free_result: Result<String, String>,
    saving_result: Result<String, String>,
    include_dev_events: bool,
    scrub_error: impl Fn(String) -> String,
) -> Result<Vec<FlexEvent>, String> {
    // Partial failures are logged here even when events() succeeds. Sanitize
    // decoded errors before either that log or the aggregate error can escape.
    let free_result = free_result.and_then(|body| decode_free_events(&body)).map_err(&scrub_error);
    let saving_result = saving_result
        .and_then(|body| decode_saving_events(&body, include_dev_events))
        .map_err(scrub_error);

    let mut events = Vec::new();
    let mut failures = Vec::new();
    match free_result {
        Ok(mut free_events) => events.append(&mut free_events),
        Err(error) => failures.push(("Free Electricity", error)),
    }
    match saving_result {
        Ok(mut saving_events) => events.append(&mut saving_events),
        Err(error) => failures.push(("Saving Sessions", error)),
    }

    if failures.len() == 2 {
        return Err(format!(
            "all Octopus event sources failed: {}",
            failures
                .into_iter()
                .map(|(source, error)| format!("{source}: {error}"))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    for (source, error) in failures {
        tracing::warn!(source, %error, "Octopus event source failed; retaining events from the other source");
    }
    events.sort_by_key(|event| event.start_ms);
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credit_responses(balance: Option<u32>) -> Vec<Result<String, String>> {
        vec![
            Ok(json!({"data":{"freeEvents":{"edges":[]}}}).to_string()),
            Ok(json!({"data":{"savingSessions":{
                "account":{"tokenBalance":balance,"joinedEvents":[]},"events":[]
            }}}).to_string()),
        ]
    }

    #[tokio::test]
    async fn credits_are_independent_account_snapshots_and_zero_is_not_unknown() {
        let a = offline_error_client(credit_responses(Some(2)));
        let b = offline_error_client(credit_responses(Some(1)));
        assert!(a.credits().is_none());
        let (ea, eb) = tokio::join!(a.events(), b.events());
        assert!(ea.unwrap().is_empty() && eb.unwrap().is_empty());
        assert_eq!(a.credits().unwrap().token_balance, 2);
        assert_eq!(b.credits().unwrap().token_balance, 1);
        assert!(a.credits().unwrap().updated_at_ms > 0);
        let zero = offline_error_client(credit_responses(Some(0)));
        zero.events().await.unwrap();
        assert_eq!(zero.credits().unwrap().token_balance, 0);
        let missing = offline_error_client(credit_responses(None));
        missing.events().await.unwrap();
        assert!(missing.credits().is_none());
        assert!(SAVING_EVENTS_QUERY_TEMPLATE.contains("tokenBalance"));
    }

    #[tokio::test]
    async fn credits_disappear_when_only_free_electricity_survives_a_failed_account_poll() {
        let mut responses = credit_responses(Some(4));
        responses.extend([
            Ok(json!({"data":{"freeEvents":{"edges":[]}}}).to_string()),
            Err("Saving Sessions unavailable".into()),
        ]);
        let client = offline_error_client(responses);
        client.events().await.unwrap();
        assert_eq!(client.credits().unwrap().token_balance, 4);
        client.events().await.unwrap(); // Existing partial-source behavior stays intact.
        assert!(client.credits().is_none(), "old credits must not look available");
    }

    #[tokio::test]
    async fn credits_are_invalidated_after_a_booking_attempt_even_if_the_response_is_lost() {
        let mut responses = credit_responses(Some(2));
        responses.push(Err("booking response lost".into()));
        responses.extend(credit_responses(Some(0)));
        let client = offline_error_client(responses);
        client.events().await.unwrap();
        assert_eq!(client.credits().unwrap().token_balance, 2);
        assert!(client.book("HOUR").await.is_err());
        assert!(client.credits().is_none(), "tokens may have been spent remotely");
        client.events().await.unwrap();
        assert_eq!(client.credits().unwrap().token_balance, 0);
    }

    #[tokio::test]
    async fn credits_preserve_a_checked_zero_balance_after_an_explicit_booking_refusal() {
        let mut responses = credit_responses(Some(0));
        responses.extend([
            Ok(json!({"data":{"bookSavingSessionsWeekendHappyHourEvent":null},
                "errors":[{"message":"Insufficient tokens", "extensions":{"errorCode":"OE-1310"}}]
            }).to_string()),
            Ok(json!({"data":{"savingSessions":{
                "account":{"joinedEvents":[]},"events":[{"id":42,"code":"HOUR"}]
            }}}).to_string()),
        ]);
        let client = offline_error_client(responses);
        client.events().await.unwrap();
        let checked = client.credits().unwrap();
        assert_eq!(client.book("HOUR").await.unwrap_err().error_code.as_deref(), Some("OE-1310"));
        assert_eq!(client.credits(), Some(checked));
    }

    #[test]
    fn decoders_preserve_raw_octopus_membership() {
        for joined in [false, true] {
            let free = json!({"data": {"freeEvents": {"edges": [{"node": {
                "code": "FREE", "name": "Free event", "startAt": "2026-10-25T07:00:00Z",
                "endAt": "2026-10-25T08:00:00Z", "isEventParticipant": joined
            }}]}}});
            let free = decode_free_events(&free.to_string()).unwrap();
            assert_eq!(free[0].octopus_confirmed, joined);
            let saving = json!({"data": {"savingSessions": {
                "account": {"joinedEvents": if joined { vec![json!({"eventId": 100})] } else { vec![] }},
                "events": [{"id": 100, "code": "WHH", "startAt": "2026-10-25T07:00:00Z",
                    "endAt": "2026-10-25T08:00:00Z", "eventType": "WEEKEND_HAPPY_HOUR",
                    "capacityStatus": "AVAILABLE", "devEvent": false, "rewardPerKwhInOctoPoints": null}]
            }}});
            let saving = decode_saving_events(&saving.to_string(), false).unwrap();
            assert_eq!(saving[0].octopus_confirmed, joined);
        }
    }

    // Every test owns distinct names; no shared production environment is changed.
    struct TestEnv(&'static str);

    impl TestEnv {
        fn set(name: &'static str, value: Option<&str>) -> Self {
            if let Some(value) = value {
                std::env::set_var(name, value);
            } else {
                std::env::remove_var(name);
            }
            Self(name)
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            std::env::remove_var(self.0);
        }
    }

    fn identifier_config() -> OctopusSiteCfg {
        serde_json::from_value(json!({
            "api_key": "${PATH}",
            "account_number": "A-UNIT-ACCOUNT",
            "supply_point": "9999999999999"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn octopus_isolation_clients_keep_credentials_and_cached_tokens_separate() {
        let _a = TestEnv::set("BESS_ISOLATION_KEY_Site_A", Some("site-a-fake-key"));
        let b_env = TestEnv::set("BESS_ISOLATION_KEY_Site_B", Some("site-b-fake-key"));
        let mut a = identifier_config();
        a.api_key = "${BESS_ISOLATION_KEY_Site_A}".into();
        a.account_number = "A-SITE_A-TEST".into();
        a.supply_point = "9990000000001".into();
        let mut b = a.clone();
        b.api_key = "${BESS_ISOLATION_KEY_Site_B}".into();
        b.account_number = "A-SITE_B-TEST".into();
        b.supply_point = "9990000000002".into();
        let mut ca = OctopusClient::from_config_in_mode(&a, false).unwrap();
        let mut cb = OctopusClient::from_config_in_mode(&b, false).unwrap();
        assert_eq!((&*ca.api_key, &*ca.account_number, &*ca.supply_point),
            ("site-a-fake-key", "A-SITE_A-TEST", "9990000000001"));
        assert_eq!((&*cb.api_key, &*cb.account_number, &*cb.supply_point),
            ("site-b-fake-key", "A-SITE_B-TEST", "9990000000002"));
        for (client, token) in [(&mut ca, "site-a-token"), (&mut cb, "site-b-token")] {
            client.test_responses = Some(Mutex::new(std::collections::VecDeque::from([
                Ok(json!({"data": {"obtainKrakenToken": {"token": token, "payload": {}}}}).to_string())
            ])));
        }
        let (ta, tb) = tokio::join!(ca.token(), cb.token());
        assert_eq!(ta.unwrap(), "site-a-token");
        assert_eq!(tb.unwrap(), "site-b-token");
        *ca.token.lock().unwrap() = None;
        assert_eq!(cb.token().await.unwrap(), "site-b-token");
        drop(b_env);
        assert!(OctopusClient::from_config_in_mode(&b, false).is_err(),
            "an unset Site B key must not fall back to Site A's valid key");
        assert_eq!(cb.cached_token().as_deref(), Some("site-b-token"));
    }

    #[test]
    fn identifiers_resolve_independently_and_literals_work() {
        let _account = TestEnv::set("BESS_TEST_RESOLVE_ACCOUNT", Some("A-PRIVATE-RESOLVED"));
        let _mpan = TestEnv::set("BESS_TEST_RESOLVE_MPAN", Some("9990000000001"));
        let mut site = identifier_config();
        for (account, mpan) in [(false, false), (true, false), (false, true), (true, true)] {
            site.account_number = if account { "${BESS_TEST_RESOLVE_ACCOUNT}" } else { "A-UNIT-ACCOUNT" }.into();
            site.supply_point = if mpan { "${BESS_TEST_RESOLVE_MPAN}" } else { "9999999999999" }.into();
            let client = OctopusClient::from_config_in_mode(&site, false).unwrap();
            assert_eq!(client.account_number, if account { "A-PRIVATE-RESOLVED" } else { "A-UNIT-ACCOUNT" });
            assert_eq!(client.supply_point, if mpan { "9990000000001" } else { "9999999999999" });
        }
    }

    #[test]
    fn identifiers_reject_unset_empty_and_whitespace_per_field() {
        let literal = identifier_config();
        for (field, name) in [
            ("account_number", "BESS_TEST_MISSING_ACCOUNT"),
            ("supply_point", "BESS_TEST_MISSING_MPAN"),
        ] {
            for value in [None, Some(""), Some(" \t\n")] {
                let _env = TestEnv::set(name, value);
                let mut site = literal.clone();
                if field == "account_number" {
                    site.account_number = format!("${{{name}}}");
                } else {
                    site.supply_point = format!("${{{name}}}");
                }
                let error = OctopusClient::from_config_in_mode(&site, false).err().expect("invalid identifier rejected");
                assert!(error.contains(field), "{error}");
                assert!(!error.contains(name), "error must name the field, not its reference");
            }
        }
    }

    #[test]
    fn identifier_references_survive_load_client_save_reload_even_when_unset() {
        use crate::adapters::toml_config::TomlConfig;
        use crate::ports::{ConfigRepo, ConfigStore};
        let path = std::env::temp_dir().join(format!("bess-identifiers-roundtrip-{}.toml", std::process::id()));
        let store = TomlConfig { path: path.clone() };
        let input = r#"
[server]
ws_addr = "127.0.0.1:0"
[[site]]
id = "identifier-test"
name = "Identifier test"
[site.octopus]
api_key = "${PATH}"
account_number = "${BESS_TEST_ROUNDTRIP_ACCOUNT}"
supply_point = "${BESS_TEST_ROUNDTRIP_MPAN}"
"#;
        std::fs::write(&path, input).unwrap();
        let account = "A-ROUNDTRIP-PRIVATE";
        let mpan = "9990000000002";
        for value in [false, true, false] {
            let _account = TestEnv::set("BESS_TEST_ROUNDTRIP_ACCOUNT", value.then_some(account));
            let _mpan = TestEnv::set("BESS_TEST_ROUNDTRIP_MPAN", value.then_some(mpan));
            let cfg = store.load().unwrap();
            let site = cfg.sites[0].octopus.as_ref().unwrap();
            let client = OctopusClient::from_config_in_mode(site, false);
            assert_eq!(client.is_ok(), value);
            store.save(&cfg).unwrap();
            let saved = std::fs::read_to_string(&path).unwrap();
            assert!(!saved.contains(account));
            assert!(!saved.contains(mpan));
            let reloaded = store.load().unwrap();
            let site = reloaded.sites[0].octopus.as_ref().unwrap();
            assert_eq!(site.account_number, "${BESS_TEST_ROUNDTRIP_ACCOUNT}");
            assert_eq!(site.supply_point, "${BESS_TEST_ROUNDTRIP_MPAN}");
        }
        std::fs::remove_file(path).unwrap();
    }

    fn offline_error_client(responses: Vec<Result<String, String>>) -> OctopusClient {
        let site = identifier_config();
        let mut client = OctopusClient::from_config_in_mode(&site, false).unwrap();
        *client.token.lock().unwrap() = Some(CachedToken {
            value: "offline-token".into(), expires_at: Instant::now() + TOKEN_LIFETIME,
        });
        client.test_responses = Some(Mutex::new(responses.into()));
        client
    }

    #[derive(Clone)]
    struct LogCapture(std::sync::Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    fn assert_scrubbed(error: &str) {
        assert!(!error.contains("A-UNIT-ACCOUNT"), "{error}");
        assert!(!error.contains("9999999999999"), "{error}");
        assert!(error.contains("<account>"), "{error}");
        assert!(error.contains("<mpan>"), "{error}");
    }

    #[tokio::test]
    async fn identifier_errors_are_scrubbed_at_every_adapter_exit() {
        let raw = "A-UNIT-ACCOUNT / 9999999999999 / A-UNIT-ACCOUNT";
        let http = format!("Octopus GraphQL 503 Service Unavailable: {raw}");
        let graphql = json!({ "errors": [{ "message": raw, "extensions": {
            "errorCode": "KT-TEST", "reason": raw
        }}]}).to_string();
        for response in [Err(http.clone()), Ok(graphql.clone())] {
            let client = offline_error_client(vec![response.clone(), response.clone()]);
            assert_scrubbed(&client.events().await.unwrap_err());
            for booking in [false, true] {
                let client = offline_error_client(vec![response.clone(), Ok(graphql.clone())]);
                let error = if booking { client.book("event").await } else { client.join("event").await }.unwrap_err();
                assert_scrubbed(&error.message);
                if response.is_ok() {
                    assert_eq!(error.error_code.as_deref(), Some("KT-TEST"));
                }
            }
        }
        let captured = std::sync::Arc::new(Mutex::new(Vec::new()));
        let writer = LogCapture(std::sync::Arc::clone(&captured));
        let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
            .with_writer(move || writer.clone()).finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        for response in [Err(http), Ok(graphql.clone())] {
            let client = offline_error_client(vec![response, Ok(SAVING_EVENTS.into())]);
            assert!(client.events().await.is_ok(), "partial failure preserves the successful source");
        }
        let logged = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
        assert_scrubbed(&logged);
        // Authentication decoding errors also pass through the same boundary.
        let client = offline_error_client(vec![Ok(graphql)]);
        *client.token.lock().unwrap() = None;
        assert_scrubbed(&client.events().await.unwrap_err());
        assert_eq!(OctopusClient::shadow_for_test().scrub_error("ordinary error".into()), "ordinary error");
    }

    const FREE_EVENTS: &str = r#"{
      "data": {"freeEvents": {"edges": [{"node": {
        "name": "Power Up", "code": "FREE-1",
        "startAt": "2026-09-09T10:00:00Z", "endAt": "2026-09-09T11:00:00Z",
        "isEventParticipant": false
      }}]}}
    }"#;

    const SAVING_EVENTS: &str = r#"{
      "data": { "savingSessions": {
        "account": {
          "joinedEvents": [{"eventId": 4911}]
        },
        "events": [
          {
            "id": 4911, "code": "SS-001",
            "startAt": "2026-09-07T16:00:00Z", "endAt": "2026-09-07T17:00:00Z",
            "status": "UPCOMING", "rewardPerKwhInOctoPoints": 3200,
            "eventType": "TURN_DOWN", "capacityStatus": "AVAILABLE", "devEvent": false
          },
          {
            "id": 4912, "code": "DEV-001",
            "startAt": "2026-09-08T16:00:00Z", "endAt": "2026-09-08T17:00:00Z",
            "status": "UPCOMING", "rewardPerKwhInOctoPoints": 1,
            "eventType": "TURN_UP", "capacityStatus": "LOW", "devEvent": true
          },
          {
            "id": 4913, "code": "HH-001",
            "startAt": "2026-09-13T12:00:00Z", "endAt": "2026-09-13T13:00:00Z",
            "status": "UPCOMING", "rewardPerKwhInOctoPoints": null,
            "eventType": "WEEKEND_HAPPY_HOUR", "capacityStatus": "FULL", "devEvent": false
          }
        ]
      }}
    }"#;

    #[test]
    fn decodes_normal_events_and_marks_an_already_joined_event() {
        let events = decode_saving_events(SAVING_EVENTS, false).unwrap();
        assert_eq!(events.len(), 2, "development event is skipped");
        assert_eq!(events[0].code, "SS-001");
        assert_eq!(events[0].kind, FlexEventKind::SavingSessionTurnDown);
        assert!(events[0].joined);
        assert_eq!(events[0].capacity_status, FlexCapacityStatus::Available);
        assert_eq!(events[0].reward_points_per_kwh, Some(3_200));
        assert_eq!(events[0].start_ms, 1_788_796_800_000);
        assert_eq!(events[1].kind, FlexEventKind::WeekendHappyHour);
        assert_eq!(events[1].capacity_status, FlexCapacityStatus::Full);

        let with_development_events = decode_saving_events(SAVING_EVENTS, true).unwrap();
        assert_eq!(with_development_events.len(), 3);
        assert_eq!(
            with_development_events[1].kind,
            FlexEventKind::SavingSessionTurnUp
        );
    }

    #[tokio::test]
    async fn shadow_rejects_join_and_book_before_token_or_http() {
        let client = OctopusClient::shadow_for_test();
        for result in [client.join("EVENT-1").await, client.book("EVENT-1").await] {
            let error = result.unwrap_err();
            assert_eq!(error.error_code.as_deref(), Some("SHADOW_WRITE_REFUSED"));
            assert!(error.message.contains("before request"));
        }
    }

    #[test]
    fn top_level_graphql_errors_in_a_200_are_failures() {
        let body = r#"{
          "data": null,
          "errors": [{"message": "account not found", "path": ["savingSessions"]}]
        }"#;
        let error = decode_saving_events(body, false).unwrap_err();
        assert!(error.contains("account not found"), "{error}");
    }

    #[test]
    fn nullable_capacity_status_decodes_as_unknown() {
        let body = SAVING_EVENTS.replacen("\"AVAILABLE\"", "null", 1);
        let events = decode_saving_events(&body, false).unwrap();
        assert_eq!(events[0].capacity_status, FlexCapacityStatus::Unknown);
    }

    #[test]
    fn skips_an_unrecognised_saving_event_type_without_losing_known_events() {
        let body = r#"{
          "data": {"savingSessions": {
            "account": {"joinedEvents": [{"eventId": 4911}]},
            "events": [
              {
                "id": 4911, "code": "SS-001",
                "startAt": "2026-09-07T16:00:00Z", "endAt": "2026-09-07T17:00:00Z",
                "rewardPerKwhInOctoPoints": 3200,
                "eventType": "TURN_DOWN", "capacityStatus": "AVAILABLE", "devEvent": false
              },
              {
                "id": 4912, "code": "PU-001",
                "startAt": "2026-09-08T16:00:00Z", "endAt": "2026-09-08T17:00:00Z",
                "rewardPerKwhInOctoPoints": 1,
                "eventType": "TURN_UP", "capacityStatus": "LOW", "devEvent": false
              },
              {
                "id": 4913, "code": "FUTURE-001",
                "startAt": "2026-09-09T16:00:00Z", "endAt": "2026-09-09T17:00:00Z",
                "rewardPerKwhInOctoPoints": null,
                "eventType": "FUTURE_DIRECTION", "capacityStatus": "FULL", "devEvent": false
              }
            ]
          }}
        }"#;

        let events = decode_saving_events(body, false).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].code, "SS-001");
        assert_eq!(events[1].code, "PU-001");
    }

    #[test]
    fn join_success_uses_the_live_payload_shape() {
        let body = r#"{
          "data": {"joinSavingSessionsEvent": {
            "joinedEventCodes": ["EVENT_907_220926"],
            "joinedEvent": {"eventId": 6472, "eventStatus": "COMPLETED"}
          }}
        }"#;
        assert_eq!(decode_join(body), Ok(()));
    }

    #[test]
    fn join_top_level_error_carries_live_code_and_reason() {
        let body = r#"{
          "data": {"joinSavingSessionsEvent":null},
          "errors":[{"message":"Account ineligible to join Saving Sessions event.",
            "path":["joinSavingSessionsEvent"],
            "extensions":{"errorCode":"OE-1308",
              "errorDescription":"Account does not meet all criteria required to join Saving Sessions event.",
              "reason":"Account cannot join event after the start of the event."}}]
        }"#;
        let error = decode_join(body).unwrap_err();
        assert_eq!(error.error_code.as_deref(), Some("OE-1308"));
        assert_eq!(
            error.message,
            "Account ineligible to join Saving Sessions event."
        );
    }

    #[test]
    fn decodes_successful_weekend_happy_hour_booking() {
        let body = r#"{
          "data": {"bookSavingSessionsWeekendHappyHourEvent": {
            "bookedEvent": {"eventId": 6472, "eventStatus": "UPCOMING"}
          }}
        }"#;
        assert_eq!(decode_booking(body), Ok(()));
    }

    #[test]
    fn booking_top_level_error_is_a_failure() {
        let body = r#"{
          "data": {"bookSavingSessionsWeekendHappyHourEvent":null},
          "errors":[{"message":"Account ineligible to join Saving Sessions event.",
            "extensions":{"errorCode":"OE-1308",
              "reason":"Account cannot join event after the start of the event."}}]
        }"#;
        let error = decode_booking(body).unwrap_err();
        assert_eq!(error.error_code.as_deref(), Some("OE-1308"));
        assert_eq!(
            error.message,
            "Account ineligible to join Saving Sessions event."
        );
    }

    #[test]
    fn insufficient_tokens_is_a_coded_booking_refusal() {
        let body = r#"{
          "data": {"bookSavingSessionsWeekendHappyHourEvent":null},
          "errors":[{"message":"Insufficient tokens to book Weekend Happy Hour event",
            "extensions":{"errorCode":"OE-1310",
              "reason":"Insufficient tokens to book Weekend Happy Hour event"}}]
        }"#;
        let error = decode_booking(body).unwrap_err();
        assert_eq!(error.error_code.as_deref(), Some("OE-1310"));
        assert!(
            error
                .message
                .contains("Insufficient tokens to book Weekend Happy Hour event"),
            "{error}"
        );
    }

    #[test]
    fn graphql_error_without_an_error_code_is_transient() {
        let body = r#"{
          "data": {"joinSavingSessionsEvent":null},
          "errors":[{"message":"temporary upstream problem"}]
        }"#;
        let error = decode_join(body).unwrap_err();
        assert_eq!(error.error_code, None);
        assert_eq!(error.message, "temporary upstream problem");
    }

    #[test]
    fn possible_errors_is_not_part_of_the_mutation_contract() {
        assert!(!JOIN_EVENT_MUTATION_TEMPLATE.contains("possibleErrors"));
        assert!(!BOOK_WEEKEND_HAPPY_HOUR_MUTATION_TEMPLATE.contains("possibleErrors"));
        assert!(JOIN_EVENT_MUTATION_TEMPLATE.contains("joinedEventCodes"));
        assert!(BOOK_WEEKEND_HAPPY_HOUR_MUTATION_TEMPLATE.contains("bookedEvent"));

        let obsolete_body = r#"{
          "data": {"joinSavingSessionsEvent": {
            "possibleErrors": [{"message": "Already joined", "code": "KT-GB-5117"}]
          }}
        }"#;
        assert_eq!(decode_join(obsolete_body), Ok(()), "dead field is ignored");
    }

    #[test]
    fn failed_join_is_idempotent_only_when_membership_contains_the_numeric_event_id() {
        let failed_join = r#"{
          "data": {"joinSavingSessionsEvent":null},
          "errors":[{"message":"Account ineligible to join Saving Sessions event.",
            "extensions":{"errorCode":"OE-1308",
              "reason":"Account cannot join event after the start of the event."}}]
        }"#;
        let membership_hit = r#"{
          "data": {"savingSessions": {
            "account": {"joinedEvents": [{"eventId": 6472}]},
            "events": [{"id": 6472, "code": "EVENT_907_220926"}]
          }}
        }"#;
        let membership_miss = r#"{
          "data": {"savingSessions": {
            "account": {"joinedEvents": []},
            "events": [{"id": 6472, "code": "EVENT_907_220926"}]
          }}
        }"#;

        let failed = decode_join(failed_join);
        assert!(settle_saving_session_mutation(
            failed,
            decode_saving_event_membership(membership_hit, "EVENT_907_220926")
        )
        .is_ok());

        let error = settle_saving_session_mutation(
            decode_join(failed_join),
            decode_saving_event_membership(membership_miss, "EVENT_907_220926"),
        )
        .unwrap_err();
        assert_eq!(error.error_code.as_deref(), Some("OE-1308"));
    }

    #[test]
    fn decodes_free_electricity_participation() {
        let events = decode_free_events(FREE_EVENTS).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, FlexEventKind::FreeElectricity);
        assert!(!events[0].joined);
        assert_eq!(events[0].capacity_status, FlexCapacityStatus::Unknown);
    }

    #[test]
    fn one_failed_event_source_does_not_discard_the_successful_source() {
        let events = collect_event_sources(
            Err("public host unavailable".into()),
            Ok(SAVING_EVENTS.into()),
            false,
            std::convert::identity,
        )
        .unwrap();

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].code, "SS-001");

        let events = collect_event_sources(
            Ok(FREE_EVENTS.into()),
            Err("backend host unavailable".into()),
            false,
            std::convert::identity,
        )
        .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].code, "FREE-1");
    }

    #[test]
    fn both_failed_event_sources_are_a_total_failure() {
        let error = collect_event_sources(
            Err("public host unavailable".into()),
            Err("backend host unavailable".into()),
            false,
            std::convert::identity,
        )
        .unwrap_err();

        assert!(
            error.contains("Free Electricity: public host unavailable"),
            "{error}"
        );
        assert!(
            error.contains("Saving Sessions: backend host unavailable"),
            "{error}"
        );
    }
}

fn error_category(error: &str) -> &'static str {
    let error = error.to_ascii_lowercase();
    if error.contains("429") || error.contains("rate limit") { "rate_limited" }
    else if error.contains("auth") || error.contains("credential") || error.contains("token") || error.contains("401") || error.contains("403") { "auth" }
    else if error.contains("connect") || error.contains("timeout") || error.contains("network") || error.contains("dns") { "network" }
    else if error.contains("graphql") || error.contains("octopus") || error.contains("http") { "api_error" }
    else { "unknown" }
}

#[cfg(test)]
impl OctopusClient {
    pub(crate) fn offline_with_key(cfg: &OctopusSiteCfg, key: String, responses: Vec<Result<String, String>>,
        requests: std::sync::Arc<Mutex<Vec<Value>>>) -> Self {
        let mut client = Self::from_config_with_key_in_mode(cfg, Some(key), false).unwrap();
        client.test_responses = Some(Mutex::new(responses.into()));
        client.test_requests = Some(requests);
        client
    }
}

#[cfg(test)]
mod account_health_tests {
    use super::*;
    #[tokio::test]
    async fn health_ok_auth_failure_ok_and_no_key_in_errors_or_logs() {
        #[derive(Clone)]
        struct Capture(std::sync::Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { self.0.lock().unwrap().extend_from_slice(b); Ok(b.len()) }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        let captured=std::sync::Arc::new(Mutex::new(vec![]));let output=captured.clone();
        let subscriber=tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).without_time().with_ansi(false)
            .with_writer(move || Capture(output.clone())).finish();
        let _guard=tracing::subscriber::set_default(subscriber);
        let key=concat!("sk_live_", "FAKE000000000009");
        let cfg=OctopusSiteCfg {api_key:String::new(),account_number:"A-00000011".into(),supply_point:"1234567890123".into(),..Default::default()};
        let auth=Ok(r#"{"data":{"obtainKrakenToken":{"token":"test-health-token","payload":{}}}}"#.into());
        let free=Ok(r#"{"data":{"freeEvents":{"edges":[]}}}"#.into());
        let saving=Ok(r#"{"data":{"savingSessions":{"account":{"tokenBalance":1,"joinedEvents":[]},"events":[]}}}"#.into());
        let client=OctopusClient::offline_with_key(&cfg,key.into(),vec![auth.clone(),free.clone(),saving.clone(),
            Err(format!("401 auth rejected {key}")),auth,free,saving],std::sync::Arc::default());
        assert!(client.events().await.is_ok());let ok=client.integration_health();assert!(ok.last_ok_ms.is_some());assert_eq!(ok.consecutive_failures,0);
        *client.token.lock().unwrap()=None;
        let error=client.events().await.unwrap_err();assert!(!error.contains(key));
        let failed=client.integration_health();assert_eq!(failed.last_error.as_deref(),Some("auth"));assert_eq!(failed.consecutive_failures,1);assert!(failed.last_error_ms.is_some());
        assert_eq!(failed.last_ok_ms,ok.last_ok_ms);
        assert!(client.events().await.is_ok());let recovered=client.integration_health();assert_eq!(recovered.last_error,None);assert_eq!(recovered.consecutive_failures,0);
        assert!(recovered.last_poll_ms.is_some());assert!(recovered.next_poll_ms.is_some());
        let health_json=serde_json::to_string(&recovered).unwrap();assert!(!health_json.contains(key));
        let logs=String::from_utf8(captured.lock().unwrap().clone()).unwrap();assert!(!logs.contains(key));
    }
    #[tokio::test]
    async fn validation_auth_failures_are_generic_even_when_upstream_echoes_key() {
        let key=concat!("sk_test_", "FAKE000000000010");
        let cfg=OctopusSiteCfg{api_key:String::new(),account_number:"A-00000011".into(),supply_point:"1234567890123".into(),..Default::default()};
        let client=OctopusClient::offline_with_key(&cfg,key.into(),vec![Err(format!("upstream {key}"))],std::sync::Arc::default());
        let error=client.validate_account().await.unwrap_err();assert_eq!(error,"Octopus rejected this key");assert!(!error.contains(key));
    }
}
