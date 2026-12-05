# History storage and charts

Pollers record `HistPoint` and alert edges through `HistoryStore`. `SqliteStore` writes
through a bounded queue and a dedicated writer thread, while queries use read-only connections.
The backend stores telemetry, alerts, event audits, cost data and access audit records.
The Influx adapter implements the history and access ports for legacy installations.
[History port](../../backend/src/ports/mod.rs), [SQLite](../../backend/src/adapters/sqlite/mod.rs),
[InfluxDB](../../backend/src/adapters/influx.rs).

REST handlers validate the site and time window before querying series or statistics. The
series response keeps requested field order and missing values. SQL queries cover bucketed
series, counter totals and window statistics. SQLite backup uses a separate consistent
snapshot. [History routes](../../backend/src/adapters/rest_api.rs), [queries](../../backend/src/adapters/sqlite/queries.rs),
[backup](../../backend/src/adapters/sqlite/backup.rs).

`SiteDetail` resolves the selected time range, chooses a bucket size using
`historyWindowSeconds` and loads charts by site and optional battery. It seeds the recent live
buffer with recorded power points and lets streamed points update it. Chart components keep
null samples as gaps. [Site detail](../../frontend/src/components/SiteDetail.tsx),
[history helpers](../../frontend/src/history.ts), [live store](../../frontend/src/store.ts),
[chart wrapper](../../frontend/src/components/ui/TimeSeries.tsx).

The history contract and SQLite tests exercise query and store semantics. REST tests cover
unavailable history and report statistics, and frontend logic tests cover range and buffer
helpers. [History contract](../../backend/src/adapters/history_contract.rs),
[SQLite tests](../../backend/src/adapters/sqlite/tests.rs), [frontend logic](../../frontend/tests/logic.test.ts).
See [backup and restore](../upgrading.md) and the [user guide](../user-guide.md#fleet-and-site-views).
