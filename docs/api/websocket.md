# WebSocket API

Upgrade `GET /ws` on the same host and port as the REST API. The listener applies the same host,
origin and authentication middleware. Under network mode the effective identity and visible site set
are captured at connection time. Reconnect after changing permissions or topology to refresh the
initial view. There are two JSON text message types. Client application messages are ignored.
Standard WebSocket control frames handle connection lifecycle, including a close frame on shutdown.
[Router and stream](../../backend/src/adapters/ws_api.rs), [wire
types](../../backend/src/domain/wire.rs).

## `hello`

Sent once after upgrade. It contains visible sites and device labels, and preserves configured site
order except for the viewer’s preferred sites, which come first. `has_source` indicates a configured
inverter source. `control_supported` indicates a registered scheduler adapter for that source type.
The topology contains no source settings. A connection without site scope can receive an empty site
list. [Wire types](../../backend/src/domain/wire.rs), [scheduler
registry](../../backend/src/adapters/registry.rs).

```json
{"type":"hello","sites":[{"id":"demo","name":"Simulated site","inverters":[{"id":"inverter","name":"Example inverter","manufacturer":"Example vendor","model":"Example model","has_source":true,"control_supported":false,"batteries":[{"id":"battery","name":"Example BMS","manufacturer":"Example vendor","model":"Example pack"}]}]}]}
```

## `snapshot`

After `hello`, the server replays latest cached readings matching the visible topology and sends
live readings. A snapshot is identified by `site`, `inverter` and optional `battery`. `ts` is Unix
time in milliseconds and `online` indicates whether the read succeeded. The numeric fields, `extra`
and `status` are individually optional. See the [telemetry field
contract](../plugins/inverter-driver.md#telemetry-fields).

```json
{"type":"snapshot","site":"demo","inverter":"inverter","online":true,"ts":900000000000,"telemetry":{"pv_power_w":1250,"battery_soc_pct":65,"inverter_power_w":-400,"extra":{"meterPower":0.8},"status":{"runningState":"Running"}}}
```

A separately sourced battery includes its ID and an offline reading carries empty telemetry.

```json
{"type":"snapshot","site":"demo","inverter":"inverter","battery":"battery","online":false,"ts":900000001000,"telemetry":{}}
```

Cache replay and the live stream can overlap, and lagging clients can miss broadcasts. Live
fleet-wide subscribers may receive snapshots for the internal `__orphan__` site although those units
are absent from `hello`. [Publisher and replay](../../backend/src/adapters/ws_api.rs), [sample
model](../../backend/src/domain/telemetry.rs), [poll units](../../backend/src/app/mod.rs).