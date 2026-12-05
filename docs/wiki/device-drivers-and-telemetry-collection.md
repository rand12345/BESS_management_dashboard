# Device drivers and telemetry collection

`TelemetrySourceFactory` validates and prepares registered source types. Its builders
resolve model maps and construct boxed `TelemetrySource` implementations for the supervisor
to poll. `Telemetry` holds typed measurements, numeric `extra` and text `status` data.
`Telemetry::set` matches mapped field names to normalized slots. Missing readings remain
optional. [Registry](../../backend/src/adapters/registry.rs),
[source port](../../backend/src/ports/mod.rs), [telemetry types](../../backend/src/domain/telemetry.rs).

| Adapter | Read path |
| --- | --- |
| [Modbus TCP](../../backend/src/adapters/modbus.rs) | Reads configured holding registers with unit, format and scale from the source and map. Connection failures discard the context for a later reconnect. |
| [MQTT](../../backend/src/adapters/mqtt.rs) | A background client subscribes once per distinct topic and timestamps every mapped field it decodes. A read omits expired fields. When there are no fresh fields, the poller publishes an offline snapshot. |
| [FoxESS Cloud](../../backend/src/adapters/foxess.rs) | Normalizes the cloud response and keeps provider work modes and fault information in text status where available. Implements a separate scheduler contract through the registry. |
| [Simulation](../../backend/src/adapters/simulated.rs) | Supplies demo telemetry through the same polling port. |

The poll task wraps each read in a snapshot with a stable unit identity. Frontend and
history consumers use those normalized fields and timestamps. [Poll task](../../backend/src/app/mod.rs),
[WebSocket wire types](../../backend/src/domain/wire.rs).

The shadow transport permits the v1 real-time telemetry query, the WorkMode settings read,
and both scheduler reads. It refuses all other paths before transport I/O.
[Shadow transport and telemetry reader](../../backend/src/adapters/foxess.rs).

MQTT unit tests cover numeric and JSON mapping, field expiry and recovery. FoxESS tests inject
transport and clock implementations to exercise its real decoder and scheduler verification. Example config
validation checks driver construction inputs. [MQTT tests](../../backend/src/adapters/mqtt.rs),
[FoxESS tests](../../backend/src/adapters/foxess.rs), [example tests](../../backend/tests/example_configs.rs).
Use the [driver guide](../plugins/inverter-driver.md) when adding a source.
