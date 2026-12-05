//! MQTT telemetry source driven by a TOML topic map. A background subscriber
//! records the latest value and receive time for each mapped field.
use crate::domain::Telemetry;
use crate::ports::{Agg, SourceErr, TelemetrySource, TopicSpec};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::Instant;

struct CachedField {
    value: f64,
    received_at: Instant,
}

pub struct MqttSource {
    cache: Arc<Mutex<BTreeMap<String, CachedField>>>,
    stale_after: Duration,
    subscriber: JoinHandle<()>,
}

impl MqttSource {
    /// `creds` is the already-resolved `(username, password)` — the caller
    /// expands any `${ENV}` refs so no secret material reaches this adapter as a
    /// config literal.
    pub fn new(
        host: &str,
        port: u16,
        base: &str,
        topics: Vec<TopicSpec>,
        creds: Option<(String, String)>,
        stale_after: Duration,
    ) -> Self {
        let cache = Arc::new(Mutex::new(BTreeMap::new()));
        let mut opt = MqttOptions::new(format!("bess-{base}"), host, port);
        opt.set_keep_alive(Duration::from_secs(5));
        if let Some((user, pass)) = creds {
            opt.set_credentials(user, pass);
        }
        let (client, mut eventloop) = AsyncClient::new(opt, 64);
        let (c, base) = (cache.clone(), base.to_string());
        // Distinct sub-topics only — many field specs share one topic (e.g. a
        // whole BMS `state` JSON), so subscribing per-spec is both wasteful and
        // can exceed the request-channel capacity before the eventloop drains it
        // (a hang). Collect the unique set first.
        let mut subs: Vec<String> = topics
            .iter()
            .map(|t| format!("{base}/{}", t.topic))
            .collect();
        subs.sort();
        subs.dedup();
        let subscriber = tokio::spawn(async move {
            for topic in &subs {
                let _ = client.subscribe(topic, QoS::AtMostOnce).await;
            }
            loop {
                match eventloop.poll().await {
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        let received_at = Instant::now();
                        let specs = topics.iter().filter(|s| p.topic == format!("{base}/{}", s.topic));
                        record_publish(&mut c.lock().unwrap(), specs, &p.payload, received_at);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!("mqtt {base}: {e}");
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        });
        Self { cache, stale_after, subscriber }
    }

    fn read_at(&self, now: Instant) -> Result<Telemetry, SourceErr> {
        let mut cache = self.cache.lock().unwrap();
        cache.retain(|_, sample| now.duration_since(sample.received_at) <= self.stale_after);
        if cache.is_empty() {
            return Err(SourceErr::Conn("no fresh MQTT telemetry".into()));
        }
        Ok(Telemetry::from_fields(
            cache.iter().map(|(field, sample)| (field.clone(), sample.value)),
        ))
    }
}

impl Drop for MqttSource {
    fn drop(&mut self) {
        self.subscriber.abort();
    }
}

impl TelemetrySource for MqttSource {
    async fn read(&mut self) -> Result<Telemetry, SourceErr> {
        self.read_at(Instant::now())
    }
}

fn record_publish<'a>(
    cache: &mut BTreeMap<String, CachedField>,
    specs: impl Iterator<Item = &'a TopicSpec>,
    payload: &[u8],
    received_at: Instant,
) {
    let text = std::str::from_utf8(payload).unwrap_or("").trim();
    let json = serde_json::from_str(text).ok();
    for spec in specs {
        if let Some(value) = decode_spec(spec, text, json.as_ref()).filter(|value| value.is_finite()) {
            cache.insert(spec.field.clone(), CachedField { value, received_at });
        }
    }
}

/// Decode one payload field per `TopicSpec`. Pipeline:
/// 1. No pointer → parse the whole payload as a bare `f64` (legacy).
/// 2. Pointer → locate the JSON value; if `map` is set treat it as a string and
///    look it up (categorical, e.g. status → alert level).
/// 3. Otherwise reduce via `agg` (scalar / array min·max·count), optionally
///    multiply by the `times` pointer, then apply `* scale + offset`.
fn decode_spec(spec: &TopicSpec, text: &str, json: Option<&serde_json::Value>) -> Option<f64> {
    let Some(ptr) = spec.pointer.as_deref() else {
        return text
            .parse::<f64>()
            .ok()
            .map(|v| v * spec.scale + spec.offset);
    };
    let root = json?;
    let at = root.pointer(ptr)?;

    if !spec.map.is_empty() {
        let s = at.as_str()?;
        return spec.map.get(s).copied().or(spec.default);
    }

    let mut n = agg_value(at, spec.agg)?;
    if let Some(tptr) = &spec.times {
        n *= as_num(root.pointer(tptr)?)?;
    }
    Some(n * spec.scale + spec.offset)
}

/// Coerce a JSON value to a number: number, bool (1/0), or numeric string.
fn as_num(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_bool().map(|b| if b { 1.0 } else { 0.0 }))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Reduce a JSON value to a scalar per the aggregation.
fn agg_value(v: &serde_json::Value, agg: Agg) -> Option<f64> {
    if agg == Agg::Value {
        return as_num(v);
    }
    let arr = v.as_array()?;
    let nums = || arr.iter().filter_map(as_num);
    match agg {
        Agg::Min => nums().reduce(f64::min),
        Agg::Max => nums().reduce(f64::max),
        Agg::MaxAbs => nums().reduce(|a, b| if b.abs() > a.abs() { b } else { a }),
        Agg::CountTruthy => Some(nums().filter(|&x| x != 0.0).count() as f64),
        Agg::AnyTruthy => Some(if nums().any(|x| x != 0.0) { 1.0 } else { 0.0 }),
        Agg::Value => unreachable!(),
    }
}

pub(super) fn prepare_source(
    table: toml::Table,
    models: &BTreeMap<String, crate::ports::ModelMap>,
) -> anyhow::Result<super::registry::StartSource> {
    use crate::domain::{resolve_secret, DataSource};
    let DataSource::Mqtt { host, port, base_topic, map, stale_after_secs, username, password } = table.try_into()? else {
        anyhow::bail!("mqtt requires host, port, base_topic and map, with a positive stale_after_secs if set");
    };
    let topics = super::registry::model_map(models, &map)?.topics.clone();
    Ok(Box::new(move |poll_interval| {
        let creds = username.zip(password).map(|(user, pass)| (resolve_secret(&user), resolve_secret(&pass)));
        let stale_after = freshness_limit(stale_after_secs, poll_interval);
        Ok(Box::new(MqttSource::new(&host, port, &base_topic, topics, creds, stale_after)))
    }))
}

fn freshness_limit(configured_secs: Option<NonZeroU64>, poll_interval: Duration) -> Duration {
    configured_secs.map_or_else(
        || poll_interval.saturating_mul(3).max(Duration::from_secs(30)),
        |seconds| Duration::from_secs(seconds.get()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::Agg;
    use std::collections::BTreeMap;

    fn spec(field: &str, pointer: Option<&str>) -> TopicSpec {
        TopicSpec {
            field: field.into(),
            topic: "t".into(),
            scale: 1.0,
            pointer: pointer.map(Into::into),
            agg: Agg::Value,
            times: None,
            offset: 0.0,
            map: BTreeMap::new(),
            default: None,
        }
    }
    fn json(s: &str) -> serde_json::Value {
        serde_json::from_str(s).unwrap()
    }

    #[tokio::test]
    async fn mqtt_expires_each_field_and_recovers_on_publish() {
        let poll_interval = Duration::from_secs(2);
        let source = MqttSource {
            cache: Arc::default(),
            stale_after: freshness_limit(None, poll_interval),
            subscriber: tokio::spawn(std::future::pending()),
        };
        let specs = [spec("battery_soc_pct", Some("/soc")), spec("cell_mv", Some("/cell"))];
        let first = Instant::now();
        let later = first + Duration::from_secs(20);
        let expired = first + Duration::from_secs(31);
        let publish = |payload: &[u8], at| {
            record_publish(&mut source.cache.lock().unwrap(), specs.iter(), payload, at);
        };

        publish(br#"{"soc":72,"cell":3300}"#, first);
        let reading = source.read_at(first).unwrap();
        assert_eq!(reading.battery_soc_pct, Some(72.0));
        assert_eq!(reading.extra["cell_mv"], 3300.0);
        publish(br#"{"cell":3310}"#, later);
        let reading = source.read_at(expired).unwrap();
        assert_eq!(reading.battery_soc_pct, None);
        assert_eq!(reading.extra["cell_mv"], 3310.0);

        let quiet = later + Duration::from_secs(31);
        assert!(matches!(source.read_at(quiet), Err(SourceErr::Conn(_))));
        publish(br#"{"soc":73}"#, quiet);
        let reading = source.read_at(quiet).unwrap();
        assert_eq!(reading.battery_soc_pct, Some(73.0));
        assert!(!reading.extra.contains_key("cell_mv"));
        assert_eq!(source.stale_after, Duration::from_secs(30));
        assert_eq!(freshness_limit(None, Duration::from_millis(15_500)), Duration::from_millis(46_500));
        assert_eq!(freshness_limit(NonZeroU64::new(10), poll_interval), Duration::from_secs(10));
    }

    #[test]
    fn bare_value() {
        assert_eq!(decode_spec(&spec("x", None), "42.5", None), Some(42.5));
        assert_eq!(decode_spec(&spec("x", None), "nan-text", None), None);
    }

    #[test]
    fn json_pointer_and_numeric_string() {
        let p = r#"{"bms":{"soc":87.3,"v":"51.2"},"t":25}"#;
        let j = json(p);
        assert_eq!(
            decode_spec(&spec("x", Some("/bms/soc")), p, Some(&j)),
            Some(87.3)
        );
        assert_eq!(
            decode_spec(&spec("x", Some("/bms/v")), p, Some(&j)),
            Some(51.2)
        );
        assert_eq!(decode_spec(&spec("x", Some("/missing")), p, Some(&j)), None);
    }

    #[test]
    fn array_aggregations() {
        let p = r#"{"cells":[10,40,25],"errs":[0,0,3,0],"ok":[false,false]}"#;
        let j = json(p);
        let mut s = spec("x", Some("/cells"));
        s.agg = Agg::Min;
        assert_eq!(decode_spec(&s, p, Some(&j)), Some(10.0));
        s.agg = Agg::Max;
        assert_eq!(decode_spec(&s, p, Some(&j)), Some(40.0));
        let mut e = spec("x", Some("/errs"));
        e.agg = Agg::CountTruthy;
        assert_eq!(decode_spec(&e, p, Some(&j)), Some(1.0));
        e.agg = Agg::AnyTruthy;
        e.scale = 2.0;
        assert_eq!(decode_spec(&e, p, Some(&j)), Some(2.0));
        let mut ok = spec("x", Some("/ok"));
        ok.agg = Agg::AnyTruthy;
        assert_eq!(decode_spec(&ok, p, Some(&j)), Some(0.0));
    }

    #[test]
    fn product_scale_offset() {
        let p = r#"{"amps":-2.0,"volts":400.0,"valid":true}"#;
        let j = json(p);
        // battery power = amps * volts
        let mut pw = spec("battery_power_w", Some("/amps"));
        pw.times = Some("/volts".into());
        assert_eq!(decode_spec(&pw, p, Some(&j)), Some(-800.0));
        // valid (true=1) → alert_level 0 via scale=-2, offset=2
        let mut al = spec("alert_level", Some("/valid"));
        al.scale = -2.0;
        al.offset = 2.0;
        assert_eq!(decode_spec(&al, p, Some(&j)), Some(0.0));
    }

    #[test]
    fn string_map() {
        let p = r#"{"status":"ACTIVE","other":"BOOM"}"#;
        let j = json(p);
        let mut s = spec("alert_level", Some("/status"));
        s.map = BTreeMap::from([("ACTIVE".into(), 0.0), ("FAULT".into(), 2.0)]);
        s.default = Some(1.0);
        assert_eq!(decode_spec(&s, p, Some(&j)), Some(0.0));
        let mut o = s.clone();
        o.pointer = Some("/other".into()); // unknown string → default
        assert_eq!(decode_spec(&o, p, Some(&j)), Some(1.0));
    }
}
