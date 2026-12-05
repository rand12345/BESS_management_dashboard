//! REST response models for the live Plants, Devices, and Alerts views.
use serde::Serialize;

/// A monitored site as shown in the Plants list.
#[derive(Serialize, Clone)]
pub struct Plant {
    pub id: String,
    pub name: String,
    /// REST has no live telemetry, so plant health is deliberately absent.
    pub status: Option<String>,
    pub country: String,
    pub city: String,
    pub commissioned: String,
    pub system_size_kwp: Option<f64>,
    pub today_yield_kwh: Option<f64>,
    pub total_yield_kwh: Option<f64>,
    pub inverter_count: usize,
}

/// A device under a plant: inverter, battery, meter, data logger, accessory.
/// `plant` is the owning site id, or empty when the device is orphaned (see
/// `assigned`). `parent_inverter` is set for batteries (their parent inverter).
#[derive(Serialize, Clone)]
pub struct Device {
    pub id: String,
    pub plant: String, // owning site id; "" when orphaned
    pub name: String,
    pub sn: String,
    pub category: String, // "Inverter" | "Battery" | "Meter" | "DataLogger" | "Accessory"
    pub soc_pct: Option<f64>, // batteries only
    pub communication: String, // "online" | "offline"
    pub grid: Option<String>, // "on_grid" | "off_grid" (inverters)
    pub status: String,   // e.g. "On Grid", "Charging", "Discharging", "Normal"
    /// false = orphaned (no site assignment); pairs with an empty `plant`.
    pub assigned: bool,
    /// For a battery, the id of its parent inverter; `None` for inverters/peripherals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_inverter: Option<String>,
    /// Whether an inverter's source has a registered scheduler adapter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_supported: Option<bool>,
}

/// A system alert/fault as shown in the Alert view.
#[derive(Serialize, Clone)]
pub struct Alert {
    pub id: String,
    pub plant: String,
    pub device_sn: String,
    pub severity: String, // "info" | "warning" | "fault"
    pub code: String,
    pub message: String,
    pub recorded_at: u64, // unix seconds; raise time when active, clear time when not
    pub active: bool,
}
