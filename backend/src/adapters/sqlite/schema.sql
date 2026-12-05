CREATE TABLE telemetry (
    site TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    inverter TEXT NOT NULL,
    battery TEXT NOT NULL,
    instance TEXT NOT NULL,
    fields BLOB NOT NULL,
    status BLOB NOT NULL,
    online INTEGER NOT NULL,
    PRIMARY KEY (site, ts_ms, inverter, battery, instance)
) WITHOUT ROWID;
CREATE INDEX telemetry_retention ON telemetry(ts_ms);

CREATE TABLE alerts (
    ts_ms INTEGER NOT NULL, site TEXT NOT NULL, device TEXT NOT NULL,
    code TEXT NOT NULL, severity TEXT NOT NULL, instance TEXT NOT NULL, body TEXT NOT NULL,
    PRIMARY KEY (ts_ms, site, device, code, severity, instance)
) WITHOUT ROWID;
CREATE TABLE flex_audit (
    ts_ms INTEGER NOT NULL, site TEXT NOT NULL, event_code TEXT NOT NULL,
    action TEXT NOT NULL, outcome TEXT NOT NULL, instance TEXT NOT NULL, body TEXT NOT NULL,
    PRIMARY KEY (ts_ms, site, event_code, action, outcome, instance)
) WITHOUT ROWID;

CREATE TABLE energy_slots (
    site TEXT NOT NULL, instance TEXT NOT NULL, ts_ms INTEGER NOT NULL, body TEXT NOT NULL,
    PRIMARY KEY (site, instance, ts_ms)
) WITHOUT ROWID;
CREATE TABLE tariff_rates (
    site TEXT NOT NULL, ts_ms INTEGER NOT NULL, direction TEXT NOT NULL,
    register TEXT NOT NULL, tariff_code TEXT NOT NULL, body TEXT NOT NULL,
    PRIMARY KEY (site, ts_ms, direction, register, tariff_code)
) WITHOUT ROWID;

CREATE TABLE sign_ins (
    ts_ms INTEGER NOT NULL, email TEXT NOT NULL, outcome TEXT NOT NULL,
    body TEXT NOT NULL, session_ms INTEGER,
    PRIMARY KEY (ts_ms, email, outcome)
) WITHOUT ROWID;
CREATE TABLE seen (
    email TEXT PRIMARY KEY, ts_ms INTEGER NOT NULL, body TEXT NOT NULL
) WITHOUT ROWID;
