//! Example of a driver that polls one fake inverter. Built only for tests.
use super::registry::StartSource;
use crate::{
    domain::Telemetry,
    ports::{ModelMap, SourceErr, TelemetrySource},
};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Settings {
    // Substitute a device address or identifier for this fake-device selector.
    device: String,
}

pub(super) fn prepare_source(
    table: toml::Table,
    _: &BTreeMap<String, ModelMap>,
) -> anyhow::Result<StartSource> {
    // Decode and validate synchronously, so check-config works offline.
    let settings: Settings = table.try_into()?;
    anyhow::ensure!(
        !settings.device.trim().is_empty(),
        "template_inverter device is required"
    );
    // Defer runtime work such as connecting or spawning a listener until called.
    Ok(Box::new(move |_| {
        Ok(Box::new(TemplateInverter { settings }))
    }))
}

struct TemplateInverter {
    settings: Settings,
}

// PROVENANCE: Synthetic fake-device frame, unverified against real hardware.
const FIXTURE: &str = "pv_kw=1.25,ac_kw=-0.4";

impl TelemetrySource for TemplateInverter {
    async fn read(&mut self) -> Result<Telemetry, SourceErr> {
        // Replace this lookup with one bounded async read. Map connection and
        // request errors to Conn, and a malformed device response to Decode.
        let frame = match self.settings.device.as_str() {
            "demo" => FIXTURE,
            "bad-frame" => "unreadable",
            _ => return Err(SourceErr::Conn("fake device unavailable".into())),
        };
        let (pv, ac) = frame
            .strip_prefix("pv_kw=")
            .and_then(|frame| frame.split_once(",ac_kw="))
            .ok_or_else(|| SourceErr::Decode("malformed fake device frame".into()))?;
        let watts = |value: &str| {
            value
                .parse::<f64>()
                .ok()
                .map(|kw| kw * 1_000.0)
                .filter(|w| w.is_finite())
                .ok_or_else(|| SourceErr::Decode("invalid fake device power".into()))
        };
        // PV production is positive. Inverter AC is positive when supplying
        // the AC bus and negative when drawing from it. Unknown fields stay absent.
        Ok(Telemetry::from_fields([
            ("pv_power_w".into(), watts(pv)?),
            ("inverter_power_w".into(), watts(ac)?),
        ]))
    }
}

#[tokio::test]
async fn template_is_constructed_and_polled_through_the_registry() {
    use super::registry::TelemetrySourceFactory;
    use crate::domain::DataSource;

    for (device, expected_error) in [
        ("demo", None),
        ("absent", Some("connect:")),
        ("bad-frame", Some("decode:")),
    ] {
        let source: DataSource = toml::from_str(&format!(
            "type = \"template_inverter\"\ndevice = \"{device}\""
        ))
        .unwrap();
        let mut source = TelemetrySourceFactory::build(&source, &BTreeMap::new(), std::time::Duration::from_secs(1)).unwrap();
        match expected_error {
            Some(prefix) => assert!(source
                .read()
                .await
                .unwrap_err()
                .to_string()
                .starts_with(prefix)),
            None => {
                let reading = source.read().await.unwrap();
                assert_eq!(reading.pv_power_w, Some(1250.0));
                assert_eq!(reading.inverter_power_w, Some(-400.0));
            }
        }
    }
    let invalid: DataSource = toml::from_str("type = \"template_inverter\"").unwrap();
    assert!(TelemetrySourceFactory::build(&invalid, &BTreeMap::new(), std::time::Duration::from_secs(1)).is_err());
}
