//! A low-level, fixture-shaped FoxESS scheduler fake. It stores raw wire JSON:
//! schedule groups deliberately have no date, so they repeat every local day.
use crate::adapters::foxess::{Clock, FoxessTransport};
use crate::sim::clock::SimClock;
use crate::sim::ledger::Provenance;
use anyhow::Result;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const GET: &str = "/op/v3/device/scheduler/get";
const ENABLE: &str = "/op/v3/device/scheduler/enable";
const FLAG_GET: &str = "/op/v0/device/scheduler/get/flag";
const FLAG_SET: &str = "/op/v1/device/scheduler/set/flag";

#[derive(Clone, Debug)]
pub struct StoredGroup {
    pub raw: Value,
    pub provenance: Provenance,
    pub appeared_ms: i64,
}

#[derive(Clone, Debug)]
pub enum Fault {
    /// The errno envelope is derived from `decode_envelope`'s public contract;
    /// the errno/message texts themselves are verbatim fixture-README captures.
    Timeout41203,
    Offline41935,
    /// A captured non-JSON HTTP failure. Production contributes the
    /// `FoxESS API 504: ` prefix when it receives this body.
    Gateway504,
    /// FoxESS applied the scheduler payload but the client lost the response.
    /// The next tick must adopt the now-identical group.
    AcknowledgementLostAfterWrite,
}

#[derive(Clone, Debug)]
pub struct FaultWindow {
    pub start_ms: i64,
    pub end_ms: i64,
    pub path: String,
    pub fault: Fault,
}

#[derive(Clone, Debug)]
struct DeviceState {
    enabled: bool,
    groups: Vec<StoredGroup>,
    previous_groups: Vec<StoredGroup>,
    stale_until_ms: i64,
    faults: Vec<FaultWindow>,
    automation_writes: u64,
}

/// The default 20-second lag is within the observed range; the 16–57 second
/// range is supported by `with_lag`.
pub struct SimDevice {
    clock: SimClock,
    lag: Duration,
    state: Mutex<DeviceState>,
}

impl SimDevice {
    pub fn new(clock: SimClock, groups: Vec<(Value, Provenance)>) -> Self {
        Self::with_lag(clock, groups, Duration::from_secs(20))
    }

    pub fn with_lag(clock: SimClock, groups: Vec<(Value, Provenance)>, lag: Duration) -> Self {
        let appeared_ms = clock.now_ms();
        Self {
            clock,
            lag,
            state: Mutex::new(DeviceState {
                enabled: true,
                groups: groups
                    .into_iter()
                    .map(|(raw, provenance)| StoredGroup {
                        raw,
                        provenance,
                        appeared_ms,
                    })
                    .collect(),
                previous_groups: Vec::new(),
                stale_until_ms: i64::MIN,
                faults: Vec::new(),
                automation_writes: 0,
            }),
        }
    }

    pub fn add_fault(&self, window: FaultWindow) {
        self.state
            .lock()
            .expect("sim device lock")
            .faults
            .push(window);
    }

    /// Harness-only mutation for the owner and Axle. This is immediate because
    /// it represents a separately observed device state, not our write path.
    pub fn replace_groups(&self, groups: Vec<Value>, provenance: Provenance) {
        let now = self.clock.now_ms();
        let mut state = self.state.lock().expect("sim device lock");
        state.groups = groups
            .into_iter()
            .map(|raw| StoredGroup {
                raw,
                provenance: provenance.clone(),
                appeared_ms: now,
            })
            .collect();
        state.previous_groups.clear();
        state.stale_until_ms = i64::MIN;
    }

    /// Actor-only replacement which preserves the provenance captured in an
    /// Axle snapshot.  It deliberately bypasses the FoxESS write accounting:
    /// this is a third party, not the automation under test.
    pub fn replace_stored_groups(&self, groups: Vec<StoredGroup>) {
        let mut state = self.state.lock().expect("sim device lock");
        state.groups = groups;
        state.previous_groups.clear();
        state.stale_until_ms = i64::MIN;
    }

    /// A harness-only owner hand-off.  Keep the original provenance: it says
    /// who created the period, while the changed wire fields make the receipt
    /// no longer ours and exercise production's semantic ownership check.
    pub fn owner_edit_group_fd_soc(&self, start_hour: u8, start_minute: u8, fd_soc: f64) -> bool {
        let mut state = self.state.lock().expect("sim device lock");
        let Some(group) = state.groups.iter_mut().find(|group| {
            group.raw["startHour"].as_u64() == Some(u64::from(start_hour))
                && group.raw["startMinute"].as_u64() == Some(u64::from(start_minute))
        }) else {
            return false;
        };
        group.raw["extraParam"]["fdSoc"] = json!(fd_soc);
        true
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.state.lock().expect("sim device lock").enabled = enabled;
    }

    pub fn groups(&self) -> Vec<StoredGroup> {
        self.state.lock().expect("sim device lock").groups.clone()
    }

    pub fn enabled(&self) -> bool {
        self.state.lock().expect("sim device lock").enabled
    }

    pub fn automation_writes(&self) -> u64 {
        self.state
            .lock()
            .expect("sim device lock")
            .automation_writes
    }

    fn fault_response(&self, path: &str) -> Option<(u16, String)> {
        let now = self.clock.now_ms();
        self.state
            .lock()
            .expect("sim device lock")
            .faults
            .iter()
            .find(|window| window.path == path && (window.start_ms..=window.end_ms).contains(&now))
            .map(|window| match window.fault {
                Fault::Timeout41203 => (200, envelope(json!(null), 41203, "Operation timeout")),
                Fault::Offline41935 => (
                    200,
                    envelope(
                        json!(null),
                        41935,
                        "Device offline, Please connect and retry",
                    ),
                ),
                // The README records this exact Tengine prefix, with an
                // ellipsis rather than a complete page; do not invent HTML.
                Fault::Gateway504 => (504, "<!DOCTYPE HTML …".into()),
                Fault::AcknowledgementLostAfterWrite => {
                    unreachable!("handled after the scheduler payload is applied")
                }
            })
    }

    fn visible_groups(state: &DeviceState, now: i64) -> Vec<Value> {
        let source = if now < state.stale_until_ms {
            &state.previous_groups
        } else {
            &state.groups
        };
        source.iter().map(|group| group.raw.clone()).collect()
    }

    fn write_groups(&self, groups: Vec<Value>) {
        let now = self.clock.now_ms();
        let mut state = self.state.lock().expect("sim device lock");
        let old = state.groups.clone();
        state.previous_groups = old.clone();
        state.groups = groups
            .into_iter()
            .map(|raw| {
                let provenance = old
                    .iter()
                    .find(|existing| existing.raw == raw)
                    .map(|existing| existing.provenance.clone())
                    .unwrap_or(Provenance::Automation);
                StoredGroup {
                    raw,
                    provenance,
                    appeared_ms: now,
                }
            })
            .collect();
        state.stale_until_ms = now.saturating_add(
            i64::try_from(self.lag.as_millis()).expect("sim lag must fit i64 milliseconds"),
        );
        state.automation_writes = state.automation_writes.saturating_add(1);
    }
}

#[async_trait]
impl FoxessTransport for SimDevice {
    async fn post_raw(&self, path: &str, body: Value) -> Result<(u16, String)> {
        let acknowledgement_lost = self
            .state
            .lock()
            .expect("sim device lock")
            .faults
            .iter()
            .any(|window| {
                window.path == path
                    && matches!(window.fault, Fault::AcknowledgementLostAfterWrite)
                    && (window.start_ms..=window.end_ms).contains(&self.clock.now_ms())
            });
        if acknowledgement_lost && path == ENABLE {
            let groups = body["groups"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("scheduler payload lacks groups"))?
                .clone();
            self.write_groups(groups);
            self.clock.advance(Duration::from_secs(2));
            anyhow::bail!("simulated FoxESS acknowledgement lost after scheduler write");
        }
        if let Some(response) = self.fault_response(path) {
            // The fake is wire-level rather than an in-memory method call:
            // account for a small request/response elapsed time. Together with
            // the production three-second verification waits this permits the
            // observed 16–57 second read-after-write lag to be confirmed.
            self.clock.advance(Duration::from_secs(2));
            return Ok(response);
        }
        let now = self.clock.now_ms();
        let response = match path {
            GET => {
                let state = self.state.lock().expect("sim device lock");
                // This numeric enable shape is verbatim from the production
                // foxess.rs test fixture, unlike the boolean flag endpoint.
                envelope(
                    json!({
                        "enable": u8::from(state.enabled),
                        "maxGroupCount": 4,
                        "groups": Self::visible_groups(&state, now),
                    }),
                    0,
                    "success",
                )
            }
            FLAG_GET => {
                let enabled = self.state.lock().expect("sim device lock").enabled;
                envelope(json!({"enable": enabled, "support": true}), 0, "success")
            }
            FLAG_SET => {
                let enabled = body["enable"].as_u64().ok_or_else(|| {
                    anyhow::anyhow!("scheduler flag payload lacks numeric enable")
                })? != 0;
                self.set_enabled(enabled);
                envelope(json!({}), 0, "success")
            }
            ENABLE => {
                let groups = body["groups"]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("scheduler payload lacks groups"))?
                    .clone();
                self.write_groups(groups);
                envelope(json!({}), 0, "success")
            }
            "/op/v0/device/setting/get" => envelope(json!({"value": "SelfUse"}), 0, "success"),
            "/op/v1/device/real/query" => envelope(json!([]), 0, "success"),
            _ => return Err(anyhow::anyhow!("SimDevice does not implement {path}")),
        };
        // See the fault branch above. This is transport latency, not a hidden
        // scheduler delay; all scheduler state changes still use `lag`.
        self.clock.advance(Duration::from_secs(2));
        Ok((200, response))
    }
}

fn envelope(result: Value, errno: i64, msg: &str) -> String {
    json!({"errno": errno, "msg": msg, "result": result}).to_string()
}

pub type SharedSimDevice = Arc<SimDevice>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::foxess::FoxessTransport;
    use crate::sim::ledger::Provenance;

    #[tokio::test]
    async fn wire_shapes_preserve_enable_quirk_and_read_after_write_lag() {
        let clock = SimClock::new(1_000);
        let device = SimDevice::new(
            clock.clone(),
            vec![(json!({"startHour": 1}), Provenance::Owner)],
        );
        let (_, get) = device.post_raw(GET, json!({})).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&get).unwrap()["result"]["enable"],
            1
        );
        let (_, flag) = device.post_raw(FLAG_GET, json!({})).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&flag).unwrap()["result"]["enable"],
            true
        );

        device
            .post_raw(
                ENABLE,
                json!({"groups": [{"startHour": 2, "unknown": "kept"}]}),
            )
            .await
            .unwrap();
        let (_, stale) = device.post_raw(GET, json!({})).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&stale).unwrap()["result"]["groups"][0]["startHour"],
            1
        );
        clock.advance(Duration::from_secs(20));
        let (_, current) = device.post_raw(GET, json!({})).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&current).unwrap()["result"]["groups"][0]["unknown"],
            "kept"
        );
        assert_eq!(device.groups()[0].provenance, Provenance::Automation);
    }

    #[tokio::test]
    async fn captured_fault_texts_use_decoder_compatible_envelopes() {
        let clock = SimClock::new(1_000);
        let device = SimDevice::new(clock.clone(), vec![]);
        device.add_fault(FaultWindow {
            start_ms: 1_000,
            end_ms: 1_000,
            path: GET.into(),
            fault: Fault::Timeout41203,
        });
        let (status, response) = device.post_raw(GET, json!({})).await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_str::<Value>(&response).unwrap()["errno"],
            41203
        );
        assert!(response.contains("Operation timeout"));
    }
}
