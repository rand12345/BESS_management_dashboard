use super::Result;
use crate::domain::cost::{CounterRow, COUNTERS, SLOT_MS};
use crate::ports::{FieldStats, SeriesPoint, SeriesQuery};
use rusqlite::{params, params_from_iter, types::Value, Connection};
use std::collections::{btree_map::Entry, BTreeMap};

const MINUTE_MS: i64 = 60_000;

pub(super) fn series(db: &Connection, query: &SeriesQuery) -> Result<Vec<SeriesPoint>> {
    if query.fields.is_empty() || query.from_ms > query.to_ms {
        return Ok(vec![]);
    }
    let width = i64::try_from(query.window_s.max(1).saturating_mul(1000)).unwrap_or(i64::MAX);
    let mut buckets = BTreeMap::new();
    // Each complete minute can use the weighted sum and sample count. The
    // edges of the requested range, and windows that cut minutes, use raw rows.
    let first = query
        .from_ms
        .saturating_add((MINUTE_MS - query.from_ms.rem_euclid(MINUTE_MS)) % MINUTE_MS);
    let last = query.to_ms.saturating_sub(MINUTE_MS - 1);
    if width % MINUTE_MS == 0 && first <= last {
        let end = (last - last.rem_euclid(MINUTE_MS)).saturating_add(MINUTE_MS - 1);
        read_series_part(db, query, width, first, last, true, &mut buckets)?;
        read_series_part(
            db,
            query,
            width,
            query.from_ms,
            first.saturating_sub(1),
            false,
            &mut buckets,
        )?;
        read_series_part(
            db,
            query,
            width,
            end.saturating_add(1),
            query.to_ms,
            false,
            &mut buckets,
        )?;
    } else {
        read_series_part(
            db,
            query,
            width,
            query.from_ms,
            query.to_ms,
            false,
            &mut buckets,
        )?;
    }
    Ok(finish_series(buckets))
}

type Buckets = BTreeMap<i64, Vec<(f64, i64)>>;

fn read_series_part(
    db: &Connection,
    query: &SeriesQuery,
    width: i64,
    from: i64,
    to: i64,
    rolled_up: bool,
    buckets: &mut Buckets,
) -> Result<()> {
    if from > to {
        return Ok(());
    }
    let (table, time) = if rolled_up {
        ("minute_rollups", "minute")
    } else {
        ("telemetry", "ts_ms")
    };
    let fields = (6..6 + query.fields.len())
        .map(|i| if rolled_up {
            format!("total(total) FILTER (WHERE field=?{i}), coalesce(sum(samples) FILTER (WHERE field=?{i}), 0)")
        } else {
            format!("total(jsonb_extract(fields, ?{i})), count(jsonb_extract(fields, ?{i}))")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {time} - CASE WHEN {time} % ?4 < 0 THEN {time} % ?4 + ?4 ELSE {time} % ?4 END
                AS bucket, {fields}
         FROM {table} WHERE site=?1 AND {time} BETWEEN ?2 AND ?3 AND (?5 IS NULL OR battery=?5)
         GROUP BY bucket ORDER BY bucket",
    );
    let args = [
        Value::from(query.site.clone()),
        Value::from(from),
        Value::from(to),
        Value::from(width),
        Value::from(query.battery.clone()),
    ]
    .into_iter()
    .chain(query.fields.iter().map(|field| {
        Value::from(if rolled_up {
            field.clone()
        } else {
            json_path(field)
        })
    }));
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(args))?;
    while let Some(row) = rows.next()? {
        let bucket = buckets
            .entry(row.get(0)?)
            .or_insert_with(|| vec![(0.0, 0); query.fields.len()]);
        for (i, (sum, count)) in bucket.iter_mut().enumerate() {
            *sum += row.get::<_, f64>(i * 2 + 1)?;
            *count += row.get::<_, i64>(i * 2 + 2)?;
        }
    }
    Ok(())
}

fn finish_series(buckets: Buckets) -> Vec<SeriesPoint> {
    buckets
        .into_iter()
        .filter(|(_, bucket)| bucket.iter().any(|(_, count)| *count != 0))
        .map(|(t, bucket)| SeriesPoint {
            t,
            v: bucket
                .into_iter()
                .map(|(sum, count)| (count != 0).then(|| sum / count as f64))
                .collect(),
        })
        .collect()
}

#[cfg(test)]
pub(super) fn series_raw(db: &Connection, query: &SeriesQuery) -> Result<Vec<SeriesPoint>> {
    let mut buckets = BTreeMap::new();
    read_series_part(
        db,
        query,
        query.window_s as i64 * 1000,
        query.from_ms,
        query.to_ms,
        false,
        &mut buckets,
    )?;
    Ok(finish_series(buckets))
}

fn json_path(field: &str) -> String {
    // Quote arbitrary field keys as JSON strings, and bind the path as data.
    format!("$.{}", serde_json::Value::String(field.into()))
}

pub(super) fn stats(
    db: &Connection,
    site: &str,
    battery: Option<&str>,
    field: &str,
    from: i64,
    to: i64,
) -> Result<FieldStats> {
    let path = json_path(field);
    let mut stats = db.query_row(
        "SELECT min(value), max(value), avg(value), count(value) FROM (
           SELECT jsonb_extract(fields, ?5) AS value FROM telemetry
           WHERE site=?1 AND ts_ms BETWEEN ?2 AND ?3 AND (?4 IS NULL OR battery=?4)
         )",
        params![site, from, to, battery, path],
        |r| {
            Ok(FieldStats {
                min: r.get(0)?,
                max: r.get(1)?,
                mean: r.get(2)?,
                count: r.get::<_, i64>(3)? as u64,
                last: None,
            })
        },
    )?;
    if stats.count > 0 {
        stats.last = db.query_row(
            "SELECT jsonb_extract(fields, ?5) AS value FROM telemetry
             WHERE site=?1 AND ts_ms BETWEEN ?2 AND ?3 AND (?4 IS NULL OR battery=?4) AND value IS NOT NULL
             ORDER BY ts_ms DESC LIMIT 1",
            params![site, from, to, battery, path], |r| r.get(0),
        )?;
    }
    Ok(stats)
}

pub(super) fn daily_totals(
    db: &Connection,
    site: &str,
    from: i64,
    to: i64,
    fields: &[String],
) -> Result<BTreeMap<String, f64>> {
    let mut totals = BTreeMap::new();
    for field in fields {
        let Entry::Vacant(entry) = totals.entry(field.clone()) else {
            continue;
        };
        let value: Option<f64> = if field == "meterPower2" {
            meter2_integral(db, site, from, to, None)?.remove(&0)
        } else {
            db.query_row(
                "SELECT sum(spread) FROM (
                   SELECT max(value)-min(value) AS spread FROM (
                     SELECT inverter, jsonb_extract(fields, ?4) AS value FROM telemetry
                     WHERE site=?1 AND ts_ms BETWEEN ?2 AND ?3
                   ) GROUP BY inverter
                 )",
                params![site, from, to, json_path(field)],
                |r| r.get(0),
            )?
        };
        if let Some(value) = value.filter(|v| v.is_finite()) {
            entry.insert(value.max(0.0));
        }
    }
    Ok(totals)
}

#[derive(Default)]
struct Integral {
    previous: Option<(i64, f64)>,
    area: f64,
}

pub(super) fn meter2_integral(
    db: &Connection,
    site: &str,
    from: i64,
    to: i64,
    slot_instance: Option<&str>,
) -> Result<BTreeMap<i64, f64>> {
    let mut stmt = db.prepare(
        "SELECT ts_ms,inverter,jsonb_extract(fields, '$.meterPower2') AS kw FROM telemetry
         WHERE site=?1 AND ts_ms>=?2 AND ts_ms<=?3 AND kw IS NOT NULL
         AND (?4 IS NULL OR (instance=?4 AND ts_ms<?3))
         ORDER BY ts_ms,inverter,battery,instance",
    )?;
    let mut rows = stmt.query(params![site, from, to, slot_instance])?;
    let (mut integrals, mut totals) = (BTreeMap::<String, Integral>::new(), BTreeMap::new());
    let slot = |time: i64| time.div_euclid(SLOT_MS) * SLOT_MS;
    let area = |delta: i64, a: f64, b: f64| -(a + b) * 0.5 * delta as f64 / 3_600_000.0;
    while let Some(row) = rows.next()? {
        let (time, inverter, kw): (i64, String, f64) = (row.get(0)?, row.get(1)?, row.get(2)?);
        let integral = integrals.entry(inverter).or_default();
        if let Some((mut prev_time, mut prev_kw)) = integral.previous.replace((time, kw)) {
            // InfluxQL's float INTEGRAL interpolates to the previous window's
            // end, then attributes the rest of the segment to the new sample's window.
            // It leaves intervening windows with no samples absent.
            if slot_instance.is_some() && slot(prev_time) != slot(time) {
                let end = slot(prev_time) + SLOT_MS;
                let edge_kw =
                    prev_kw + (kw - prev_kw) * (end - prev_time) as f64 / (time - prev_time) as f64;
                integral.area += area(end - prev_time, prev_kw, edge_kw);
                *totals.entry(slot(prev_time)).or_insert(0.0) += integral.area;
                integral.area = 0.0;
                prev_time = end;
                prev_kw = edge_kw;
            }
            integral.area += area(time - prev_time, prev_kw, kw);
        }
    }
    for Integral { previous, area } in integrals.into_values() {
        if let Some((time, _)) = previous {
            match slot_instance {
                Some(_) if time != slot(time) => *totals.entry(slot(time)).or_insert(0.0) += area,
                None if time != 0 => *totals.entry(0).or_insert(0.0) += area,
                _ => {}
            }
        }
    }
    totals.retain(|_, value| value.is_finite());
    for value in totals.values_mut() {
        *value = value.max(0.0);
    }
    Ok(totals)
}

pub(super) fn cost_counters(
    db: &Connection,
    site: &str,
    instance: &str,
    from: i64,
    to: i64,
) -> Result<Vec<Vec<CounterRow>>> {
    let fields = COUNTERS
        .iter()
        .map(|key| format!("jsonb_extract(fields, '$.{key}')"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = db.prepare(&format!(
        "SELECT inverter, ts_ms, {fields} FROM telemetry
         WHERE site=?1 AND instance=?2 AND ts_ms>=?3 AND ts_ms<?4 ORDER BY ts_ms,inverter,battery"
    ))?;
    let mut rows = stmt.query(params![site, instance, from.saturating_sub(SLOT_MS), to])?;
    let mut by_inverter = BTreeMap::<String, Vec<CounterRow>>::new();
    while let Some(row) = rows.next()? {
        let values = [
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
            row.get(7)?,
        ];
        if values.iter().all(Option::is_none) {
            continue;
        }
        let start_ms = row.get::<_, i64>(1)?.div_euclid(SLOT_MS) * SLOT_MS;
        let slots = by_inverter.entry(row.get(0)?).or_default();
        if let Some(slot) = slots.last_mut().filter(|slot| slot.start_ms == start_ms) {
            for (counter, value) in slot.counters.iter_mut().zip(values) {
                if value.is_some() {
                    *counter = value;
                }
            }
        } else {
            slots.push(CounterRow {
                start_ms,
                counters: values,
            });
        }
    }
    Ok(by_inverter.into_values().collect())
}
