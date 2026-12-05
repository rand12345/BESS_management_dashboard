//! Read-only Octopus REST data. The transport is injectable and all failures
//! crossing this boundary use fixed messages (never URLs or response bodies).
use crate::domain::cost::TariffRate;
use async_trait::async_trait;
use serde_json::Value;

pub use crate::domain::cost::CostInputs;

#[async_trait]
pub trait CostHttp: Send + Sync {
    async fn get(
        &self,
        path: &str,
        query: &[(String, String)],
        authenticated: bool,
    ) -> Result<Value, String>;
}

pub struct OctopusCostHttp<'a> {
    pub client: &'a reqwest::Client,
    pub key: &'a str,
}

#[async_trait]
impl CostHttp for OctopusCostHttp<'_> {
    async fn get(
        &self,
        path: &str,
        query: &[(String, String)],
        authenticated: bool,
    ) -> Result<Value, String> {
        let mut req = self
            .client
            .get(format!("https://api.octopus.energy{path}"))
            .query(query);
        if authenticated {
            req = req.basic_auth(self.key, Some(""));
        }
        let response = req
            .send()
            .await
            .map_err(|_| "Octopus cost transport unavailable".to_string())?;
        if !response.status().is_success() {
            return Err(
                if response.status().as_u16() == 401 || response.status().as_u16() == 403 {
                    "Octopus cost authentication failed"
                } else {
                    "Octopus cost request failed"
                }
                .into(),
            );
        }
        response
            .json()
            .await
            .map_err(|_| "Octopus cost response invalid".into())
    }
}

pub fn product_code(tariff: &str) -> Result<String, String> {
    let parts: Vec<_> = tariff.split('-').collect();
    if parts.len() < 4
        || parts[0] != "E"
        || parts.last().is_none_or(|p| p.len() != 1)
        || !tariff
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("Octopus tariff code invalid".into());
    }
    Ok(parts[2..parts.len() - 1].join("-"))
}

pub fn timestamp(v: &Value) -> Option<i64> {
    v.as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
}
fn iso(t: i64) -> Result<String, String> {
    chrono::DateTime::from_timestamp_millis(t)
        .map(|d| d.to_rfc3339())
        .ok_or_else(|| "Octopus cost time invalid".into())
}

async fn pages(
    http: &dyn CostHttp,
    path: &str,
    params: &[(String, String)],
    auth: bool,
) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    // A bounded walk, with an explicit error on truncation. Never follow a
    // server-supplied URL carrying account identifiers or credentials.
    for page in 1..=200 {
        let mut q = params.to_vec();
        q.push(("page".into(), page.to_string()));
        let data = http
            .get(path, &q, auth)
            .await
            .map_err(|_| "Octopus cost data unavailable".to_string())?;
        rows.extend(
            data.get("results")
                .and_then(Value::as_array)
                .ok_or("Octopus cost results invalid")?
                .iter()
                .cloned(),
        );
        if data.get("next").is_none_or(Value::is_null) {
            return Ok(rows);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err("Octopus cost pagination incomplete".into())
}

async fn register_rates(
    http: &dyn CostHttp,
    tariff: &str,
    direction: &str,
    register: &str,
    from: i64,
    to: i64,
) -> Result<Vec<TariffRate>, String> {
    let product = product_code(tariff)?;
    let path =
        format!("/v1/products/{product}/electricity-tariffs/{tariff}/{register}-unit-rates/");
    let params = vec![
        ("period_from".into(), iso(from)?),
        ("period_to".into(), iso(to)?),
        ("page_size".into(), "1500".into()),
    ];
    pages(http, &path, &params, false)
        .await?
        .iter()
        .map(|v| {
            Ok(TariffRate {
                direction: direction.into(),
                register: register.into(),
                tariff_code: tariff.into(),
                from_ms: timestamp(&v["valid_from"]).ok_or("Octopus rate start invalid")?,
                to_ms: if v["valid_to"].is_null() {
                    None
                } else {
                    Some(timestamp(&v["valid_to"]).ok_or("Octopus rate end invalid")?)
                },
                value_inc_vat: v["value_inc_vat"]
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .ok_or("Octopus rate value invalid")?,
            })
        })
        .collect()
}

pub async fn unit_rates(
    http: &dyn CostHttp,
    tariff: &str,
    direction: &str,
    from: i64,
    to: i64,
) -> Result<Vec<TariffRate>, String> {
    let standard = register_rates(http, tariff, direction, "standard", from, to).await?;
    if !standard.is_empty() {
        return Ok(standard);
    }
    let mut day = register_rates(http, tariff, direction, "day", from, to).await?;
    let night = register_rates(http, tariff, direction, "night", from, to).await?;
    if day.is_empty() || night.is_empty() {
        return Err("Octopus tariff rates unavailable".into());
    }
    day.extend(night);
    Ok(day)
}

/// One account response supplies import/export agreements and all candidate
/// meter serials. Serial and account identifiers never leave this function.
pub async fn fetch_inputs(
    http: &dyn CostHttp,
    account: &str,
    supply: &str,
    from: i64,
    to: i64,
    meter_from: i64,
) -> Result<CostInputs, String> {
    if ![account, supply]
        .iter()
        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        return Err("Octopus cost account configuration invalid".into());
    }
    let data = http
        .get(&format!("/v1/accounts/{account}/"), &[], true)
        .await
        .map_err(|_| "Octopus cost account unavailable".to_string())?;
    let properties = data["properties"]
        .as_array()
        .ok_or("Octopus cost account invalid")?;
    let mut output = CostInputs::default();
    for property in properties {
        let Some(points) = property["electricity_meter_points"].as_array() else {
            continue;
        };
        let Some(import) = points.iter().find(|p| {
            p["mpan"].as_str() == Some(supply) && p["is_export"].as_bool() == Some(false)
        }) else {
            continue;
        };
        for point in points
            .iter()
            .filter(|p| std::ptr::eq(*p, import) || p["is_export"].as_bool() == Some(true))
        {
            let direction = if point["is_export"] == true {
                "export"
            } else {
                "import"
            };
            if let Some(agreements) = point["agreements"].as_array() {
                for a in agreements {
                    let begin =
                        timestamp(&a["valid_from"]).ok_or("Octopus agreement start invalid")?;
                    let end = timestamp(&a["valid_to"]);
                    if begin >= to || end.is_some_and(|t| t <= from) {
                        continue;
                    }
                    let tariff = a["tariff_code"]
                        .as_str()
                        .ok_or("Octopus agreement tariff invalid")?;
                    for mut r in unit_rates(
                        http,
                        tariff,
                        direction,
                        from.max(begin),
                        to.min(end.unwrap_or(to)),
                    )
                    .await?
                    {
                        r.from_ms = r.from_ms.max(begin);
                        r.to_ms = match (r.to_ms, end) {
                            (Some(a), Some(b)) => Some(a.min(b)),
                            (a, b) => a.or(b),
                        };
                        output.rates.push(r);
                    }
                }
            }
        }
        let meters = import["meters"]
            .as_array()
            .ok_or("Octopus import meters unavailable")?;
        let mut succeeded = false;
        for meter in meters {
            let Some(serial) = meter["serial_number"]
                .as_str()
                .filter(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            else {
                continue;
            };
            let path =
                format!("/v1/electricity-meter-points/{supply}/meters/{serial}/consumption/");
            let params = vec![
                ("period_from".into(), iso(meter_from)?),
                ("period_to".into(), iso(to)?),
                ("page_size".into(), "1500".into()),
                ("order_by".into(), "period".into()),
            ];
            let Ok(rows) = pages(http, &path, &params, true).await else {
                continue;
            };
            succeeded = true;
            if rows.is_empty() {
                continue;
            }
            for row in rows {
                if let (Some(start), Some(end), Some(kwh)) = (
                    timestamp(&row["interval_start"]),
                    timestamp(&row["interval_end"]),
                    row["consumption"].as_f64(),
                ) {
                    if start >= meter_from
                        && end <= to
                        && end - start == crate::domain::cost::SLOT_MS
                        && kwh.is_finite()
                        && kwh >= 0.0
                    {
                        output.meter.insert(start, kwh);
                    }
                }
            }
            if !output.meter.is_empty() {
                break;
            }
        }
        if !succeeded {
            return Err("Octopus import consumption unavailable".into());
        }
        if !output.rates.iter().any(|r| r.direction == "import") {
            return Err("Octopus import agreements unavailable".into());
        }
        return Ok(output);
    }
    Err("Octopus import supply unavailable".into())
}
