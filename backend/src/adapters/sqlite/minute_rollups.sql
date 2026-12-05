CREATE TABLE minute_rollups (
    site TEXT NOT NULL,
    minute INTEGER NOT NULL,
    battery TEXT NOT NULL,
    field TEXT NOT NULL,
    total REAL NOT NULL,
    samples INTEGER NOT NULL,
    PRIMARY KEY (site, minute, battery, field)
) WITHOUT ROWID;

-- Backfill databases created by the first schema version.
INSERT INTO minute_rollups
SELECT site, ts_ms - ((ts_ms % 60000 + 60000) % 60000), battery, field.key,
    sum(field.value), count(*)
FROM telemetry, json_each(telemetry.fields) AS field
GROUP BY 1, 2, 3, 4;

CREATE TRIGGER telemetry_rollup_insert AFTER INSERT ON telemetry BEGIN
    INSERT INTO minute_rollups
    SELECT NEW.site, NEW.ts_ms - ((NEW.ts_ms % 60000 + 60000) % 60000), NEW.battery,
        field.key, field.value, 1
    FROM json_each(NEW.fields) AS field WHERE true
    ON CONFLICT DO UPDATE SET total = total + excluded.total, samples = samples + 1;
END;

-- A duplicate point merges fields, just like the Influx write. Update sums
-- by the difference and count a field only when the old point lacked it.
CREATE TRIGGER telemetry_rollup_update AFTER UPDATE OF fields ON telemetry BEGIN
    INSERT INTO minute_rollups
    SELECT NEW.site, NEW.ts_ms - ((NEW.ts_ms % 60000 + 60000) % 60000), NEW.battery,
        key, current - coalesce(previous, 0), previous IS NULL
    FROM (
        SELECT key, value AS current, jsonb_extract(OLD.fields, '$.' || json_quote(key)) AS previous
        FROM json_each(NEW.fields)
    )
    WHERE previous IS NULL OR current != previous
    ON CONFLICT DO UPDATE SET total = total + excluded.total, samples = samples + excluded.samples;
END;

CREATE TRIGGER telemetry_rollup_delete AFTER DELETE ON telemetry BEGIN
    UPDATE minute_rollups
    SET total = total - jsonb_extract(OLD.fields, '$.' || json_quote(field)),
        samples = samples - 1
    WHERE site = OLD.site AND battery = OLD.battery
        AND minute = OLD.ts_ms - ((OLD.ts_ms % 60000 + 60000) % 60000)
        AND jsonb_extract(OLD.fields, '$.' || json_quote(field)) IS NOT NULL;
    DELETE FROM minute_rollups WHERE site = OLD.site AND battery = OLD.battery
        AND minute = OLD.ts_ms - ((OLD.ts_ms % 60000 + 60000) % 60000) AND samples = 0;
END;
