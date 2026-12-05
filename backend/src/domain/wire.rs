use crate::domain::{Site, Snapshot};
use serde::Serialize;

/// Versioned WebSocket protocol (server → client). Internally tagged by
/// `type`; the frontend mirrors this shape. New variants extend, never break.
///   { "type": "hello", "sites": [...] }
///   { "type": "snapshot", "site": "...", "inverter": "...", "battery"?: "...", "telemetry": {...} }
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Sent once on connect: the sanitized `Site → Inverter → Battery` topology
    /// (no data sources — see `WireSite`).
    Hello { sites: Vec<WireSite> },
    /// Sent on every new normalised reading.
    Snapshot(Snapshot),
}

/// Client-facing topology for the `hello` message, built from the domain `Site`
/// tree. Deliberately **omits every `DataSource`** so broker hosts, device
/// topics and credential refs never reach the browser (the REST layer redacts
/// passwords; the WS topology carries no connection detail at all).
#[derive(Debug, Clone, Serialize)]
pub struct WireSite {
    pub id: String,
    pub name: String,
    pub inverters: Vec<WireInverter>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WireInverter {
    pub id: String,
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    /// True if this inverter polls its own telemetry (not a Generic placeholder).
    /// Lets the UI distinguish a real inverter from a battery-parent without
    /// exposing the source.
    pub has_source: bool,
    pub control_supported: bool,
    pub batteries: Vec<WireDevice>,
}

/// A leaf device in the wire topology (a battery). Identity + labels only.
#[derive(Debug, Clone, Serialize)]
pub struct WireDevice {
    pub id: String,
    pub name: String,
    pub manufacturer: String,
    pub model: String,
}

impl WireSite {
    /// Project a domain `Site` into the sanitized wire shape (drops sources).
    pub fn from_site(s: &Site) -> Self {
        WireSite {
            id: s.id.clone(),
            name: s.name.clone(),
            inverters: s
                .inverters
                .iter()
                .map(|inv| WireInverter {
                    id: inv.id.clone(),
                    name: inv.name.clone(),
                    manufacturer: inv.manufacturer.clone(),
                    model: inv.model.clone(),
                    has_source: inv.source.is_some(),
                    control_supported: crate::adapters::registry::SchedulerControlFactory::supports(inv),
                    batteries: inv
                        .batteries
                        .iter()
                        .map(|b| WireDevice {
                            id: b.id.clone(),
                            name: b.name.clone(),
                            manufacturer: b.manufacturer.clone(),
                            model: b.model.clone(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}
