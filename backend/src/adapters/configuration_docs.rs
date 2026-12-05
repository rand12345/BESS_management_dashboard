//! Field names come from Serde, including defaults, optional fields and renames.
use super::{BatteryRow, InvRow, PeripheralRow, Raw, SiteRow};
use crate::{
    adapters::auth::{AuthConfig, UserCfg},
    domain::{
        cost::TariffConfig, AlertChannel, AlertRule, AlertThresholds, AlertTrigger, DataSource,
        EnergyProviderConfig, FlexActionMap, FlexPolicy, FoxessPvSource, OctopusSiteCfg,
        SiteMeta, VppSettings,
    },
    ports::{
        AuthSettings, CfAccessCfg, HistoryCfg, LegacyAdmin, ModelMap, NarrativeCfg, NotifyCfg, OllamaCfg,
        RegSpec, ServerCfg, TopicSpec,
    },
};
use serde::{de, Deserialize, Serialize};

const DOC: &str = include_str!("../../../docs/configuration.md");

struct StructFields<'a>(&'a mut &'static [&'static str]);

impl<'de> de::Deserializer<'de> for StructFields<'_> {
    type Error = de::value::Error;

    fn deserialize_struct<V: de::Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, Self::Error> {
        *self.0 = fields;
        Err(de::Error::custom("field names captured"))
    }

    fn deserialize_any<V: de::Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
        Err(de::Error::custom("expected a config struct"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf option unit
        unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
    }
}

fn assert_field(prefix: &str, field: &str) {
    let path = if prefix.is_empty() {
        field.to_owned()
    } else {
        format!("{prefix}.{field}")
    };
    assert!(
        DOC.lines()
            .any(|line| line.starts_with(&format!("| `{path}` |"))),
        "missing documented config key {path}"
    );
}

pub(in crate::adapters) fn assert_struct<T: for<'de> Deserialize<'de>>(prefix: &str) {
    let mut fields = &[][..];
    let _ = T::deserialize(StructFields(&mut fields));
    assert!(
        !fields.is_empty(),
        "no Serde fields captured for {}",
        std::any::type_name::<T>()
    );
    for field in fields {
        assert_field(prefix, field);
    }
}

// Serde's internally tagged enums decode through deserialize_any. Construct the
// tagged variants with their optional fields populated to check their wire keys.
fn assert_variant(value: impl Serialize, prefix: &str) {
    let value = serde_json::to_value(value).unwrap();
    for key in value.as_object().unwrap().keys() {
        assert_field(prefix, key);
    }
}

#[test]
fn documents_main_config_and_users_sidecar_fields() {
    assert_struct::<Raw>("");
    assert_struct::<ServerCfg>("server");
    assert_struct::<HistoryCfg>("history");
    assert_struct::<NarrativeCfg>("narrative");
    assert_struct::<OllamaCfg>("ollama");
    assert_struct::<AuthSettings>("auth");
    assert_struct::<LegacyAdmin>("tailnet");
    assert_struct::<NotifyCfg>("notify");
    assert_struct::<AlertThresholds>("alerts");
    assert_struct::<SiteRow>("site");
    assert_struct::<SiteMeta>("site.meta");
    assert_struct::<AlertRule>("site.alert_rules");
    assert_struct::<VppSettings>("site.vpp");
    // Flattened settings serialize as one table. Populate the optional
    // policy fields so both table spellings get full field coverage.
    let policy = FlexPolicy {
        poll_ms: Some(900_000),
        charge_power_w: Some(1.0),
        discharge_power_w: Some(1.0),
        target_soc_pct: Some(90.0),
        discharge_floor_soc_pct: Some(30.0),
        ..Default::default()
    };
    assert_variant(OctopusSiteCfg { policy: policy.clone(), ..Default::default() }, "site.octopus");
    assert_variant(EnergyProviderConfig {
        kind: "template".into(),
        policy,
        settings: toml::Table::new(),
    }, "site.energy_provider");
    assert_struct::<FlexActionMap>("site.octopus.actions");
    assert_struct::<FlexActionMap>("site.energy_provider.actions");
    assert_struct::<TariffConfig>("site.tariff");
    assert_struct::<InvRow>("inverter");
    assert_struct::<BatteryRow>("battery");
    assert_struct::<PeripheralRow>("peripheral");
    assert_struct::<ModelMap>("models.<name>");
    assert_struct::<RegSpec>("models.<name>.registers");
    assert_struct::<TopicSpec>("models.<name>.topics");
    assert_struct::<AuthConfig>("");
    assert_struct::<CfAccessCfg>("cf_access");
    assert_struct::<UserCfg>("users");
}

#[test]
fn documents_tagged_config_variant_fields() {
    let sources = [
        DataSource::Simulated,
        DataSource::ModbusTcp {
            host: String::new(),
            port: 502,
            unit: 1,
            map: String::new(),
        },
        DataSource::Mqtt {
            host: String::new(),
            port: 1883,
            base_topic: String::new(),
            map: String::new(),
            stale_after_secs: std::num::NonZeroU64::new(30),
            username: Some(String::new()),
            password: Some(String::new()),
        },
        DataSource::FoxessCloud {
            device_sn: String::new(),
            api_key: String::new(),
            poll_ms: Some(60_000),
            pv_source: FoxessPvSource::Meter2,
        },
    ];
    for source in sources {
        assert_variant(source, "source");
    }
    for trigger in [
        AlertTrigger::SocLow { pct: 0.0 },
        AlertTrigger::Offline { minutes: 1 },
        AlertTrigger::Fault,
    ] {
        assert_variant(trigger, "site.alert_rules.trigger");
    }
    for channel in [
        AlertChannel::WhatsApp {
            number: String::new(),
        },
        AlertChannel::Email {
            address: String::new(),
        },
        AlertChannel::Webhook { url: String::new() },
    ] {
        assert_variant(channel, "site.alert_rules.channels");
    }
}
