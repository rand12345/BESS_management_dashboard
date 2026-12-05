use super::*;
use std::time::Instant;

#[tokio::test]
#[ignore = "populates an on-disk database with 31.5 million samples"]
async fn series_one_year_at_one_hertz() {
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("history.db");
    let store = SqliteStore::open(path.clone(), "production", 400)
        .await
        .unwrap();
    let start_ms = (now_ms() - 365 * DAY).div_euclid(3_600_000) * 3_600_000;
    let seconds = 365 * 24 * 60 * 60;
    let started = Instant::now();
    store.transaction(move |tx| {
        // Bulk-load the exact same raw rows and minute aggregates as the
        // writer would produce. Benchmark reads separately from ingestion.
        use rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER;
        tx.set_db_config(SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
        let result = tx.execute(
            "WITH RECURSIVE sample(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM sample WHERE i+1<?1)
             INSERT INTO telemetry SELECT 'year', ?2 + i*1000, 'inverter', '', 'production',
               jsonb_object('pv_power_w', i%3600, 'battery_soc_pct', i%100, 'generation', i/1000.0),
               jsonb('{}'), 1 FROM sample",
            params![seconds, start_ms],
        );
        tx.set_db_config(SQLITE_DBCONFIG_ENABLE_TRIGGER, true)?;
        result?;
        tx.execute(
            "WITH RECURSIVE minute(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM minute WHERE i+1<?1)
             INSERT INTO minute_rollups
             SELECT 'year', ?2 + i*60000, '', 'pv_power_w', ((i%60)*60+29.5)*60, 60 FROM minute
             UNION ALL SELECT 'year', ?2 + i*60000, '', 'battery_soc_pct',
               CASE i%5 WHEN 0 THEN 1770 WHEN 1 THEN 3370 WHEN 2 THEN 2970 WHEN 3 THEN 2570 ELSE 4170 END,
               60 FROM minute
             UNION ALL SELECT 'year', ?2 + i*60000, '', 'generation', (i*60+29.5)*0.06, 60 FROM minute",
            params![seconds / 60, start_ms],
        )?;
        Ok(())
    }).await.unwrap();
    eprintln!(
        "seeded {seconds} samples in {:?} ({} bytes on disk including WAL)",
        started.elapsed(),
        std::fs::metadata(&path).unwrap().len()
            + std::fs::metadata(path.with_extension("db-wal")).map_or(0, |m| m.len())
    );
    for duration in [DAY, 30 * DAY, 365 * DAY] {
        let query = SeriesQuery {
            site: "year".into(),
            battery: None,
            fields: ["pv_power_w", "battery_soc_pct", "generation"]
                .map(str::to_owned)
                .to_vec(),
            from_ms: start_ms,
            to_ms: start_ms + duration - 1,
            window_s: 3600,
        };
        let raw_query = query.clone();
        let started = Instant::now();
        let raw = store
            .read(move |db| queries::series_raw(db, &raw_query))
            .await
            .unwrap();
        let raw_time = started.elapsed();
        let started = Instant::now();
        let rolled = store.series(query).await.unwrap();
        eprintln!(
            "{} day(s), {} hourly buckets: raw {raw_time:?}, rollup {:?}",
            duration / DAY,
            rolled.len(),
            started.elapsed()
        );
        assert_eq!(raw.len() as i64, duration / 3_600_000);
        assert_eq!(raw.len(), rolled.len());
        for (original, aggregate) in raw.iter().zip(&rolled) {
            assert_eq!(original.t, aggregate.t);
            for (a, b) in original.v.iter().zip(&aggregate.v) {
                assert!((a.unwrap() - b.unwrap()).abs() < 1e-8);
            }
        }
    }
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn retention_preserves_the_durable_ledger_and_separates_access_audit() {
    let work = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(work.path().join("history.db"), "production", 400)
        .await
        .unwrap();
    let now = now_ms();
    for days in [3, 399, 401] {
        let ts_ms = now - days * DAY;
        store.record(HistPoint {
            site: "site".into(),
            inverter: "inverter".into(),
            battery: None,
            ts_ms,
            online: true,
            telemetry: Default::default(),
        });
        store.record_alert(AlertRecord {
            site: "site".into(),
            device: "inverter".into(),
            code: "code".into(),
            severity: "warning".into(),
            message: "message".into(),
            active: true,
            ts_ms,
        });
        store.record_seen(SeenRecord {
            email: format!("person-{days}@example.invalid"),
            time_ms: ts_ms,
            ip: String::new(),
            country: String::new(),
        });
    }
    store
        .transaction(move |tx| {
            tx.execute(
                "INSERT INTO energy_slots VALUES ('site','production',?1,'{}')",
                [now - 500 * DAY],
            )?;
            tx.execute(
                "INSERT INTO tariff_rates VALUES ('site',?1,'import','day','tariff','{}')",
                [now - 500 * DAY],
            )?;
            prune(tx, now, 400)?;
            Ok(())
        })
        .await
        .unwrap();
    let counts = store
        .read(|db| {
            [
                "telemetry",
                "alerts",
                "seen",
                "energy_slots",
                "tariff_rates",
                "schema_version",
            ]
            .iter()
            .map(|table| {
                Ok(
                    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                )
            })
            .collect::<Result<Vec<_>>>()
        })
        .await
        .unwrap();
    assert_eq!(counts, [2, 2, 1, 1, 1, 2]);
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn minute_rollups_merge_updates_and_respect_partial_query_boundaries() {
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("history.db");
    let store = SqliteStore::open(path.clone(), "production", 400)
        .await
        .unwrap();
    let minute = now_ms().div_euclid(3_600_000) * 3_600_000;
    let record = |offset, power, soc| {
        store.record(HistPoint {
            site: "site".into(),
            inverter: "inverter".into(),
            battery: Some("battery".into()),
            ts_ms: minute + offset,
            online: true,
            telemetry: crate::domain::Telemetry {
                pv_power_w: power,
                battery_soc_pct: soc,
                ..Default::default()
            },
        });
    };
    record(1000, Some(100.0), Some(40.0));
    record(1000, Some(10.0), None);
    record(2000, Some(20.0), None);
    record(61_000, Some(60.0), None);
    // Include a sample just beyond the inclusive query boundary.
    record(64_000, Some(1000.0), None);
    store.test_flush().await;

    let query = SeriesQuery {
        site: "site".into(),
        battery: Some("battery".into()),
        fields: vec!["pv_power_w".into(), "battery_soc_pct".into()],
        from_ms: minute,
        to_ms: minute + 63_000,
        window_s: 3600,
    };
    let rolled = store.series(query.clone()).await.unwrap();
    // The two samples rolled up in the complete minute carry twice the
    // weight of the one raw sample from the partial minute.
    assert_eq!(rolled.len(), 1);
    assert_eq!(rolled[0].v, [Some(30.0), Some(40.0)]);
    let edge = store
        .series(SeriesQuery {
            from_ms: minute + 1001,
            ..query
        })
        .await
        .unwrap();
    assert_eq!(edge[0].v, [Some(40.0), None]);

    record(65_000, Some(55.0), None);
    store.shutdown().await.unwrap();
    let db = Connection::open(path).unwrap();
    let count = db
        .query_row("SELECT count(*) FROM telemetry", [], |r| r.get::<_, i64>(0))
        .unwrap();
    assert_eq!(count, 5);
}
