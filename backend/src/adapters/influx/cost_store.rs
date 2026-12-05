//! Durable cost ledger: never writes to, alters, or makes a default RP.
use super::{esc_lit, esc_tag, InfluxResp, InfluxStore};
use crate::domain::cost::*;
use serde_json::{Map, Value};

pub fn retention_statement(db: &str) -> String {
    format!(
        "CREATE RETENTION POLICY \"energy_forever\" ON \"{}\" DURATION INF REPLICATION 1",
        db.replace('\\', "\\\\").replace('"', "\\\"")
    )
}
pub async fn prepare(store: &InfluxStore) -> Result<(), String> {
    let db = store.db.replace('\\', "\\\\").replace('"', "\\\"");
    let series = store
        .query(format!("SHOW RETENTION POLICIES ON \"{db}\""))
        .await
        .map_err(|_| "cost retention lookup failed".to_string())?;
    if series.iter().any(|s| {
        s.columns.iter().position(|c| c == "name").is_some_and(|i| {
            s.values
                .iter()
                .any(|r| r.get(i).and_then(Value::as_str) == Some("energy_forever"))
        })
    }) {
        return Ok(());
    }
    let response = store
        .client
        .post(format!("{}/query", store.base))
        .form(&[
            ("db", store.db.clone()),
            ("q", retention_statement(&store.db)),
        ])
        .send()
        .await
        .map_err(|_| "cost retention creation failed".to_string())?;
    if !response.status().is_success() {
        return Err("cost retention creation failed".into());
    }
    let parsed: InfluxResp = response
        .json()
        .await
        .map_err(|_| "cost retention response invalid".to_string())?;
    if parsed.results.iter().any(|r| r.error.is_some()) {
        return Err("cost retention creation failed".into());
    }
    Ok(())
}
pub fn counters_statement(site: &str, instance: &str, from: i64, to: i64) -> String {
    let fields = COUNTERS
        .iter()
        .map(|c| format!("last(\"{c}\") AS \"{c}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!("SELECT {fields} FROM telemetry WHERE site='{}' AND instance='{}' AND time >= {}ms AND time < {to}ms GROUP BY inverter,time(30m) fill(none)",esc_lit(site),esc_lit(instance),from-SLOT_MS)
}
pub async fn counters(
    store: &InfluxStore,
    site: &str,
    from: i64,
    to: i64,
) -> Result<Vec<Vec<CounterRow>>, String> {
    let series = store
        .query(counters_statement(site, &store.instance, from, to))
        .await
        .map_err(|_| "cost counters unavailable".to_string())?;
    Ok(series
        .into_iter()
        .map(|s| {
            s.values
                .iter()
                .filter_map(|row| {
                    let get = |c: &str| {
                        s.columns
                            .iter()
                            .position(|v| v == c)
                            .and_then(|i| row.get(i))
                    };
                    Some(CounterRow {
                        start_ms: get("time")?.as_i64()?,
                        counters: std::array::from_fn(|i| get(COUNTERS[i]).and_then(Value::as_f64)),
                    })
                })
                .collect()
        })
        .collect())
}
pub fn slots_statement(site: &str, instance: &str, from: i64, to: i64) -> String {
    format!("SELECT * FROM \"energy_forever\".\"energy_30m\" WHERE site='{}' AND instance='{}' AND time >= {from}ms AND time < {to}ms ORDER BY time",esc_lit(site),esc_lit(instance))
}
pub async fn slots(
    store: &InfluxStore,
    site: &str,
    from: i64,
    to: i64,
) -> Result<Vec<EnergySlot>, String> {
    let series = store
        .query(slots_statement(site, &store.instance, from, to))
        .await
        .map_err(|_| "cost ledger unavailable".to_string())?;
    let mut out = Vec::new();
    for s in series {
        for row in s.values {
            let mut obj: Map<String, Value> = s.columns.iter().cloned().zip(row).collect();
            let time = obj.remove("time").ok_or("cost slot time missing")?;
            obj.insert("start_ms".into(), time);
            if obj.remove("priced") != Some(Value::Bool(true)) {
                for k in ["rate_p", "cost_p", "baseline_p", "solar_value_p"] {
                    obj.insert(k.into(), Value::Null);
                }
            }
            if obj.get("happy_hour_start_ms").and_then(Value::as_i64) == Some(0) {
                obj.insert("happy_hour_start_ms".into(), Value::Null);
            }
            out.push(
                serde_json::from_value(Value::Object(obj))
                    .map_err(|_| "cost slot invalid".to_string())?,
            );
        }
    }
    Ok(out)
}
pub fn slot_line(site: &str, instance: &str, s: &EnergySlot) -> String {
    format!("energy_30m,site={},instance={} imp_kwh={},exp_kwh={},load_kwh={},pv_kwh={},chg_kwh={},dis_kwh={},imp_source=\"{}\",rate_p={},export_rate_p={},offpeak={},happy_hour={},cost_p={},baseline_p={},solar_value_p={},glitch={},glitches={}i,happy_hour_start_ms={}i,saving_sessions={}i,priced={} {}",
        esc_tag(site),esc_tag(instance),s.imp_kwh,s.exp_kwh,s.load_kwh,s.pv_kwh,s.chg_kwh,s.dis_kwh,
        if s.imp_source == "meter" { "meter" } else { "foxess" },s.rate_p.unwrap_or(0.0),s.export_rate_p,s.offpeak,s.happy_hour,
        s.cost_p.unwrap_or(0.0),s.baseline_p.unwrap_or(0.0),s.solar_value_p.unwrap_or(0.0),s.glitch,s.glitches,s.happy_hour_start_ms.unwrap_or(0),s.saving_sessions,s.rate_p.is_some(),s.start_ms)
}
async fn write(store: &InfluxStore, lines: String) -> Result<(), String> {
    if lines.is_empty() {
        return Ok(());
    }
    let response = store
        .client
        .post(format!("{}/write", store.base))
        .query(&[
            ("db", store.db.as_str()),
            ("rp", "energy_forever"),
            ("precision", "ms"),
        ])
        .body(lines)
        .send()
        .await
        .map_err(|_| "cost ledger write failed".to_string())?;
    if !response.status().is_success() {
        return Err("cost ledger write failed".into());
    }
    Ok(())
}
pub async fn write_slots(
    store: &InfluxStore,
    site: &str,
    slots: &[EnergySlot],
) -> Result<(), String> {
    write(
        store,
        slots
            .iter()
            .map(|s| slot_line(site, &store.instance, s))
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .await
}
pub fn rates_statement(site: &str) -> String {
    format!(
        "SELECT * FROM \"energy_forever\".\"tariff_rates\" WHERE site='{}' ORDER BY time",
        esc_lit(site)
    )
}
pub async fn rates(store: &InfluxStore, site: &str) -> Result<Vec<TariffRate>, String> {
    // Tags are selected explicitly: Influx otherwise returns GROUP BY tags
    // outside the values array. This query has no grouping.
    let query = rates_statement(site).replace(
        "SELECT *",
        "SELECT direction,register,tariff_code,value_inc_vat,valid_to_ms",
    );
    let series = store
        .query(query)
        .await
        .map_err(|_| "cost rates unavailable".to_string())?;
    let mut out = Vec::new();
    for s in series {
        for row in s.values {
            let obj: Map<String, Value> = s.columns.iter().cloned().zip(row).collect();
            let string = |key: &str| {
                obj.get(key)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| "cost rate invalid".to_string())
            };
            let end = obj
                .get("valid_to_ms")
                .and_then(Value::as_i64)
                .ok_or("cost rate end invalid")?;
            out.push(TariffRate {
                direction: string("direction")?,
                register: string("register")?,
                tariff_code: string("tariff_code")?,
                from_ms: obj
                    .get("time")
                    .and_then(Value::as_i64)
                    .ok_or("cost rate time invalid")?,
                to_ms: (end != i64::MAX).then_some(end),
                value_inc_vat: obj
                    .get("value_inc_vat")
                    .and_then(Value::as_f64)
                    .ok_or("cost rate value invalid")?,
            });
        }
    }
    Ok(out)
}
pub fn rate_line(site: &str, r: &TariffRate) -> String {
    format!("tariff_rates,site={},direction={},register={},tariff_code={} value_inc_vat={},valid_to_ms={}i {}",esc_tag(site),esc_tag(&r.direction),esc_tag(&r.register),esc_tag(&r.tariff_code),r.value_inc_vat,r.to_ms.unwrap_or(i64::MAX),r.from_ms)
}
pub async fn write_rates(
    store: &InfluxStore,
    site: &str,
    rates: &[TariffRate],
) -> Result<(), String> {
    write(
        store,
        rates
            .iter()
            .map(|r| rate_line(site, r))
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retention_and_qualified_reads_never_change_defaults() {
        assert_eq!(
            retention_statement("solar"),
            "CREATE RETENTION POLICY \"energy_forever\" ON \"solar\" DURATION INF REPLICATION 1"
        );
        assert!(!retention_statement("solar").contains("DEFAULT"));
        assert!(slots_statement("s", "production", 0, SLOT_MS)
            .contains("FROM \"energy_forever\".\"energy_30m\""));
        assert!(rates_statement("s").contains("FROM \"energy_forever\".\"tariff_rates\""));
        let q = counters_statement("s", "production", SLOT_MS, 2 * SLOT_MS);
        assert!(q.contains("time >= 0ms"));
        assert!(q.contains("last(\"gridConsumption\")"));
        assert!(q.contains("GROUP BY inverter,time(30m) fill(none)"));
    }
}
