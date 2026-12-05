//! Read-only Axle Energy VPP event adapter.
//!
//! This adapter issues **GET only** to Axle. Axle applies and removes FoxESS
//! scheduler entries through its own integration; this dashboard must only
//! report the event. An active event has this shape:
//! `{"start_time":"2030-01-01T17:30:00+00:00","end_time":"2030-01-01T18:30:00+00:00","import_export":"export","opted_out":false,"updated_at":"2030-01-01T15:40:29.052535+00:00"}`.
//! An idle response has nullable event fields:
//! `{"start_time":null,"end_time":null,"import_export":null,"opted_out":false,"updated_at":"2030-01-01T20:45:24.094502+00:00"}`.
use crate::domain::{AxleDirection, AxleEvent};
use crate::ports::{AxleEventSource, AxleEventSourceFactory};
use chrono::DateTime;
use reqwest::Client;
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;

const EVENT_URL: &str = "https://api.axle.energy/vpp/home-assistant/event";
/// Identifies the dashboard to the Axle API.
const HTTP_USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);

pub struct AxleClient {
    client: Client,
    api_key: String,
}

impl AxleClient {
    pub fn new(api_key: String) -> Result<Self, String> {
        if api_key.trim().is_empty() {
            return Err("Axle API-key reference is unset or empty".into());
        }
        let client = Client::builder()
            .https_only(true)
            .user_agent(HTTP_USER_AGENT)
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self { client, api_key })
    }
}

#[async_trait::async_trait]
impl AxleEventSource for AxleClient {
    async fn events(&self) -> Result<Vec<AxleEvent>, String> {
        // Intentionally GET-only. Axle owns all scheduler writes itself.
        let response = self
            .client
            .get(EVENT_URL)
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|error| format!("Axle event request failed: {error}"))?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .await
            .map_err(|error| format!("Axle event response could not be read: {error}"))?;
        decode_event(status, &body)
    }
}

#[derive(Default)]
pub struct AxleClientFactory;

impl AxleEventSourceFactory for AxleClientFactory {
    fn source(&self, resolved_api_key: String) -> Result<Arc<dyn AxleEventSource>, String> {
        Ok(Arc::new(AxleClient::new(resolved_api_key)?))
    }
}

#[derive(Deserialize)]
struct RawAxleEvent {
    #[serde(default)]
    start_time: Option<String>,
    end_time: Option<String>,
    #[serde(default)]
    import_export: Option<String>,
    #[serde(default)]
    opted_out: Option<bool>,
    #[serde(default)]
    updated_at: Option<String>,
}

/// Decode the single-object Axle endpoint. The port returns a vector so the
/// public API remains stable if Axle later supports multiple events.
fn decode_event(status: u16, body: &str) -> Result<Vec<AxleEvent>, String> {
    if status == 204 {
        return Ok(assumed_no_event(status, body));
    }
    if !(200..300).contains(&status) {
        return Err(format!("Axle event API returned HTTP {status}"));
    }
    if body.trim().is_empty() || body.trim() == "null" {
        return Ok(assumed_no_event(status, body));
    }

    let raw: RawAxleEvent = serde_json::from_str(body)
        .map_err(|error| format!("invalid Axle event response: {error}"))?;
    let Some(start_time) = raw.start_time else {
        return Ok(assumed_no_event(status, body));
    };
    let start_ms = parse_datetime_ms("start_time", &start_time)?;
    let end_time = raw
        .end_time
        .ok_or_else(|| "Axle event response omitted end_time".to_string())?;
    let end_ms = parse_datetime_ms("end_time", &end_time)?;
    if end_ms <= start_ms {
        return Err("Axle event window is empty or inverted".into());
    }
    let import_export = raw
        .import_export
        .ok_or_else(|| "Axle event response omitted import_export".to_string())?;
    let direction = match import_export.as_str() {
        "import" => AxleDirection::Import,
        "export" => AxleDirection::Export,
        other => return Err(format!("unknown Axle import_export value {other:?}")),
    };
    let updated_at_ms = raw
        .updated_at
        .as_deref()
        .map(|value| parse_datetime_ms("updated_at", value))
        .transpose()?;

    Ok(vec![AxleEvent {
        start_ms,
        end_ms,
        direction,
        opted_out: raw
            .opted_out
            .ok_or_else(|| "Axle event response omitted opted_out".to_string())?,
        updated_at_ms,
    }])
}

fn assumed_no_event(status: u16, body: &str) -> Vec<AxleEvent> {
    let body_preview: String = body.chars().take(200).collect();
    tracing::info!(
        status,
        body = %body_preview,
        "assuming this Axle response shape means no event"
    );
    vec![]
}

fn parse_datetime_ms(field: &str, value: &str) -> Result<i64, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.timestamp_millis())
        .map_err(|error| format!("invalid Axle {field} {value:?}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACTIVE_EVENT: &str = r#"{"start_time":"2030-01-01T17:30:00+00:00","end_time":"2030-01-01T18:30:00+00:00","import_export":"export","opted_out":false,"updated_at":"2030-01-01T15:40:29.052535+00:00"}"#;
    const NO_EVENT: &str = r#"{"start_time":null,"end_time":null,"import_export":null,"opted_out":false,"updated_at":"2030-01-01T20:45:24.094502+00:00"}"#;

    #[test]
    fn decodes_active_event_body() {
        let events = decode_event(200, ACTIVE_EVENT).unwrap();
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.start_ms, 1_893_519_000_000);
        assert_eq!(event.end_ms, 1_893_522_600_000);
        assert_eq!(event.direction, AxleDirection::Export);
        assert!(!event.opted_out);
        assert_eq!(event.updated_at_ms, Some(1_893_512_429_052));
    }

    #[test]
    fn no_event_shapes_decode_to_an_empty_list() {
        for (status, body) in [
            (204, ""),
            (200, ""),
            (200, "null"),
            (200, "{}"),
            (200, r#"{"start_time":null}"#),
            (200, NO_EVENT),
        ] {
            assert_eq!(decode_event(status, body).unwrap(), Vec::<AxleEvent>::new());
        }
    }

    #[test]
    fn not_found_is_an_error_not_a_no_event() {
        // A 404 can mean that Axle moved or renamed the endpoint; do not hide it as an empty event list.
        assert!(decode_event(404, "not found")
            .unwrap_err()
            .contains("HTTP 404"));
    }

    #[test]
    fn assumed_no_event_logs_and_returns_an_empty_list() {
        assert_eq!(assumed_no_event(404, "not found"), Vec::<AxleEvent>::new());
    }

    #[test]
    fn unknown_direction_is_an_error() {
        let body = ACTIVE_EVENT.replace("\"export\"", "\"sideways\"");
        assert!(decode_event(200, &body)
            .unwrap_err()
            .contains("import_export"));
    }

    #[test]
    fn unparseable_start_time_is_an_error() {
        let body = ACTIVE_EVENT.replace("2030-01-01T17:30:00+00:00", "not-a-time");
        assert!(decode_event(200, &body).unwrap_err().contains("start_time"));
    }

    #[test]
    fn inverted_window_is_an_error() {
        let body = ACTIVE_EVENT.replace("2030-01-01T18:30:00+00:00", "2030-01-01T16:30:00+00:00");
        assert!(decode_event(200, &body)
            .unwrap_err()
            .contains("empty or inverted"));
    }
}
