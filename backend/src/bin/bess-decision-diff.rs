//! Compare live production and shadow planning evidence from `flex_audit`.
//! This binary is deliberately read-only: it only sends an InfluxQL query.

use anyhow::{bail, Context};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Decision { site: String, event: String, outcome: String, dry_run: String, details: String, at: String }

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut hours = 24_i64;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--hours" => hours = args.next().context("--hours requires a value")?.parse().context("invalid --hours")?,
            "--help" | "-h" => { println!("usage: bess-decision-diff [--hours N]"); return Ok(()); }
            _ => bail!("unknown argument {arg:?}"),
        }
    }
    if hours <= 0 { bail!("--hours must be positive"); }
    let url = std::env::var("BESS_HISTORY_URL").unwrap_or_else(|_| "http://127.0.0.1:8086".into());
    let db = std::env::var("BESS_HISTORY_DB").unwrap_or_else(|_| "bess".into());
    let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
    let from_ms = now_ms - hours * 60 * 60 * 1_000;
    let query = format!("SELECT action,outcome,dry_run,details,event_code,site FROM flex_audit WHERE action='decision' AND time >= {from_ms}ms AND time <= {now_ms}ms ORDER BY time ASC");
    let body: Value = reqwest::Client::new().get(format!("{url}/query"))
        .query(&[("db", db.as_str()), ("q", query.as_str()), ("epoch", "ms")])
        .send().await?.error_for_status()?.json().await?;
    let mut by_instance: BTreeMap<String, BTreeMap<(String, String), Decision>> = BTreeMap::new();
    for result in body["results"].as_array().into_iter().flatten() {
        for series in result["series"].as_array().into_iter().flatten() {
            let instance = series["tags"]["instance"].as_str().unwrap_or("production").to_owned();
            let columns = series["columns"].as_array().context("Influx series has no columns")?;
            for row in series["values"].as_array().into_iter().flatten() {
                let value = |name: &str| columns.iter().position(|column| column.as_str() == Some(name))
                    .and_then(|index| row.get(index)).and_then(Value::as_str).unwrap_or("").to_owned();
                let decision = Decision { at: value("time"), site: value("site"), event: value("event_code"), outcome: value("outcome"), dry_run: value("dry_run"), details: value("details") };
                if !decision.site.is_empty() && !decision.event.is_empty() {
                    by_instance.entry(instance.clone()).or_default().entry((decision.site.clone(), decision.event.clone())).or_insert(decision);
                }
            }
        }
    }
    let production = by_instance.remove("production").unwrap_or_default();
    let shadow = by_instance.remove("shadow").unwrap_or_default();
    if production.is_empty() || shadow.is_empty() { bail!("decision diff needs production and shadow decision audits in the last {hours} h"); }
    let mut keys = production.keys().chain(shadow.keys()).cloned().collect::<Vec<_>>();
    keys.sort(); keys.dedup();
    let mut divergences = Vec::new();
    for key in &keys {
        if production.get(key).map(|d| (&d.outcome, &d.details)) != shadow.get(key).map(|d| (&d.outcome, &d.details)) { divergences.push(key.clone()); }
    }
    println!("# Shadow decision diff ({hours} h)\n");
    println!("{} divergence(s) across {} event(s).", divergences.len(), keys.len());
    for key in divergences.iter().chain(keys.iter().filter(|key| !divergences.contains(key))) {
        let render = |value: Option<&Decision>| value.map(|d| format!("{} at {} (dry_run={}): {}", d.outcome, d.at, d.dry_run, d.details)).unwrap_or_else(|| "MISSING".into());
        println!("\n{} / {}\n  production: {}\n  shadow:     {}", key.0, key.1, render(production.get(key)), render(shadow.get(key)));
    }
    if !divergences.is_empty() { bail!("unexplained shadow divergences"); }
    println!("\nPASS: no divergence.");
    Ok(())
}
