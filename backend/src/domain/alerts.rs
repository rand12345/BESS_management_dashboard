//! Modular alert configuration. An `AlertRule` pairs a trigger condition
//! with one or more delivery `AlertChannel`s. Channels are an open enum so new
//! transports (email, webhook, …) drop in without touching call sites. Delivery
//! is STUBBED — `deliver_stub` logs the message; nothing is actually sent.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use crate::ports::{InstanceMode, NotifyCfg, NotifyFormat};
use crate::domain::resolve_secret;

/// The payload that reaches the owner's configured webhook.  This is separate
/// from the historical alert record: control outcomes have an event code and
/// must be delivered even when historical persistence is disabled.
#[derive(Debug, Clone, Serialize)]
pub struct OwnerNotification {
    pub title: String,
    pub message: String,
    pub severity: String,
    pub site: String,
    pub event_code: String,
    pub ts: i64,
}

#[async_trait::async_trait]
pub trait NotificationSink: Send + Sync {
    async fn deliver(&self, notification: OwnerNotification) -> Result<(), String>;
}

/// A bounded, best-effort delivery queue. `notify` only performs a `try_send`,
/// so no control-loop operation can wait for DNS, TLS, or a slow webhook.
#[derive(Clone)]
pub struct NotificationDispatcher {
    sender: Option<mpsc::Sender<OwnerNotification>>,
    seen: Arc<Mutex<HashSet<String>>>,
    instance: InstanceMode,
}

impl NotificationDispatcher {
    pub fn disabled() -> Self {
        Self { sender: None, seen: Arc::new(Mutex::new(HashSet::new())), instance: InstanceMode::production() }
    }

    pub fn queued(sink: Arc<dyn NotificationSink>) -> Self {
        // Some simulator constructors run on worker threads before their
        // current-thread Tokio runtime is entered. They remain network-free;
        // a live process and normal tests always have a runtime here.
        if tokio::runtime::Handle::try_current().is_err() {
            return Self::disabled();
        }
        let (sender, mut receiver) = mpsc::channel::<OwnerNotification>(128);
        tokio::spawn(async move {
            while let Some(notification) = receiver.recv().await {
                // A notification is useful late; retry briefly, but never let
                // this worker become an unbounded retry queue.
                for attempt in 0..3 {
                    let result = tokio::time::timeout(
                        std::time::Duration::from_secs(3),
                        sink.deliver(notification.clone()),
                    ).await;
                    if matches!(result, Ok(Ok(()))) { break; }
                    if attempt < 2 { tokio::time::sleep(std::time::Duration::from_millis(150)).await; }
                }
            }
        });
        Self { sender: Some(sender), seen: Arc::new(Mutex::new(HashSet::new())), instance: InstanceMode::production() }
    }

    /// Resolve the target only when the process starts.  Neither this method
    /// nor the HTTP sink logs the resolved URL.
    pub fn from_config(config: Option<&NotifyCfg>) -> Self {
        let Some(config) = config.filter(|config| config.enabled) else {
            return Self::disabled();
        };
        let url = resolve_secret(&config.webhook_url);
        if url.is_empty() {
            tracing::warn!(target: "alerts", "owner notifications enabled but webhook environment reference is unset");
            return Self::disabled();
        }
        Self::queued(Arc::new(WebhookNotificationSink {
            client: reqwest::Client::new(),
            url,
            format: config.format,
        }))
    }

    pub fn for_instance(mut self, instance: InstanceMode) -> Self {
        self.instance = instance;
        self
    }

    /// Deduplicate a condition for one event during this process lifetime.
    /// The event code is part of the key, so a later event remains visible.
    pub fn notify(&self, condition: &str, notification: OwnerNotification) {
        let key = format!("{}:{}:{}", notification.site, notification.event_code, condition);
        let mut seen = self.seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !seen.insert(key) { return; }
        drop(seen);
        if let Some(sender) = &self.sender {
            let notification = if self.instance.is_shadow() {
                OwnerNotification { title: format!("[SHADOW] {}", notification.title), message: format!("[SHADOW] {}", notification.message), ..notification }
            } else { notification };
            if sender.try_send(notification).is_err() {
                tracing::warn!(target: "alerts", "owner notification queue is full or unavailable");
            }
        }
    }
}

struct WebhookNotificationSink {
    client: reqwest::Client,
    url: String,
    format: NotifyFormat,
}

#[async_trait::async_trait]
impl NotificationSink for WebhookNotificationSink {
    async fn deliver(&self, notification: OwnerNotification) -> Result<(), String> {
        let request = match self.format {
            NotifyFormat::Json => self.client.post(&self.url).json(&notification),
            NotifyFormat::Ntfy => self.client.post(&self.url)
                .header("Title", &notification.title)
                .header("Priority", &notification.severity)
                .body(notification.message),
        };
        request.send().await.map_err(|error| error.to_string())?
            .error_for_status().map_err(|error| error.to_string())?;
        Ok(())
    }
}

/// A user-configured alert rule for a site. Persisted alongside the site in the
/// TOML config and edited via `PUT /api/plants/:id/alert-rules`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertRule {
    pub id: String,
    /// Human-readable label, e.g. "Battery low".
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub trigger: AlertTrigger,
    /// Where to deliver when the trigger fires (modular; delivery stubbed).
    #[serde(default)]
    pub channels: Vec<AlertChannel>,
}

/// What makes a rule fire. Extensible — add a variant to add a condition.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AlertTrigger {
    /// Battery state-of-charge drops below `pct` percent.
    SocLow { pct: f64 },
    /// A device has been offline for at least `minutes`.
    Offline { minutes: u32 },
    /// Any fault-severity device alert is raised.
    Fault,
}

/// A delivery channel. Open enum so channels are pluggable; the WhatsApp number
/// is stored (and validated E.164) but never dispatched in the POC.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AlertChannel {
    /// WhatsApp message to an E.164 number. Delivery STUBBED.
    WhatsApp { number: String },
    /// Email notification (extensible; stubbed).
    Email { address: String },
    /// Outbound webhook POST (extensible; stubbed).
    Webhook { url: String },
}

impl AlertChannel {
    /// Validate the channel's address/target. Returns an error string suitable
    /// for a 400 response when the value is malformed.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            AlertChannel::WhatsApp { number } => {
                if is_e164(number) {
                    Ok(())
                } else {
                    Err(format!(
                        "invalid E.164 WhatsApp number: {number:?} (expected +<country><digits>)"
                    ))
                }
            }
            AlertChannel::Email { address } => {
                if address.contains('@') && !address.starts_with('@') && !address.ends_with('@') {
                    Ok(())
                } else {
                    Err(format!("invalid email address: {address:?}"))
                }
            }
            AlertChannel::Webhook { url } => {
                if url.starts_with("http://") || url.starts_with("https://") {
                    Ok(())
                } else {
                    Err(format!("invalid webhook url: {url:?} (must be http(s))"))
                }
            }
        }
    }

    /// STUB delivery: log that a message *would* be sent. No network call. This
    /// is the single pluggable seam — a real implementation swaps the body per
    /// variant without changing any rule-evaluation caller. Not wired to an
    /// evaluation loop yet (no rule engine in the POC), hence `dead_code`.
    #[allow(dead_code)]
    pub fn deliver_stub(&self, msg: &str) {
        match self {
            AlertChannel::WhatsApp { number } => {
                tracing::info!(target: "alerts", "[stub] WhatsApp → {number}: {msg}")
            }
            AlertChannel::Email { address } => {
                tracing::info!(target: "alerts", "[stub] Email → {address}: {msg}")
            }
            AlertChannel::Webhook { url } => {
                tracing::info!(target: "alerts", "[stub] Webhook → {url}: {msg}")
            }
        }
    }
}

/// Minimal E.164 check: leading `+`, then 7–15 digits, no other characters.
fn is_e164(s: &str) -> bool {
    let Some(digits) = s.strip_prefix('+') else {
        return false;
    };
    let len = digits.len();
    (7..=15).contains(&len) && digits.bytes().all(|b| b.is_ascii_digit())
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e164_accepts_valid_and_rejects_invalid() {
        assert!(is_e164("+447911123456"));
        assert!(is_e164("+15551234"));
        assert!(!is_e164("447911123456")); // no +
        assert!(!is_e164("+44 7911 123456")); // spaces
        assert!(!is_e164("+123")); // too short
        assert!(!is_e164("+1234567890123456")); // too long
    }

    #[test]
    fn channel_validation() {
        assert!(AlertChannel::WhatsApp {
            number: "+447911123456".into()
        }
        .validate()
        .is_ok());
        assert!(AlertChannel::WhatsApp {
            number: "nope".into()
        }
        .validate()
        .is_err());
        assert!(AlertChannel::Email {
            address: "a@example.com".into()
        }
        .validate()
        .is_ok());
        assert!(AlertChannel::Webhook {
            url: "https://x/y".into()
        }
        .validate()
        .is_ok());
        assert!(AlertChannel::Webhook {
            url: "ftp://x".into()
        }
        .validate()
        .is_err());
    }
}
