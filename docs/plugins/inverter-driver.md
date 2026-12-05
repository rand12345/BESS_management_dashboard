# Inverter and BMS drivers

Implement `TelemetrySource` for one device. Its `read(&mut self)` returns a `Send` future yielding a
normalized `Telemetry` sample or `SourceErr`. Keep connection state in the adapter. Return `Conn`
when transport or device availability prevents a read and `Decode` when a received payload cannot be
interpreted. Error strings are written to logs, so omit credentials and identifying payloads. A
failed read publishes an offline snapshot with empty telemetry. A successful read marks the unit
online, while data freshness requires at least one finite numeric reading. Missing alert inputs
leave prior alert state intact. [Port](../../backend/src/ports/mod.rs), [polling and alert
edges](../../backend/src/app/mod.rs).

- [Telemetry fields](#telemetry-fields)
- [Polling and source selection](#polling-and-source-selection)
- [Add a driver](#add-a-driver)

## Telemetry fields

All measurements are optional. Omit unavailable values and use zero only to represent an observed
zero. `Telemetry::set` routes the three named numeric fields below into typed slots. Other numeric
fields go into the optional `extra` map. Text goes into the optional `status` map. Both maps are
omitted on the wire when empty. Drivers can add arbitrary extra fields. Give each added field a
documented unit and sign before consumers depend on it. [Telemetry
type](../../backend/src/domain/telemetry.rs).

| Typed field | Unit | Meaning |
| --- | --- | --- |
| `pv_power_w` | W | PV output, positive for production. FoxESS converts `pvPower` from kW, or uses negated `meterPower2` clamped at zero for AC-coupled PV. |
| `battery_soc_pct` | % | State of charge, 0–100. FoxESS reads `SoC`. |
| `inverter_power_w` | W | Signed inverter AC power. Positive supplies the AC bus and negative draws from it. FoxESS converts `generationPower` from kW. |

[FoxESS normalization](../../backend/src/adapters/foxess.rs), [AC sign and
display](../../frontend/src/components/EnergyFlow.tsx).

| Numeric `extra` key | Unit | Meaning and sign |
| --- | --- | --- |
| `battery_power_w` | W | Positive charging, negative discharging. |
| `meterPower` | kW | Positive grid import, negative export. |
| `gridConsumptionPower`, `feedinPower` | kW | Nonnegative grid import and export magnitudes, respectively. Their difference is signed grid power. The money breaker can integrate import power as a fallback. |
| `batChargePower`, `batDischargePower` | kW | Nonnegative charge and discharge magnitudes. Their difference is signed battery power. |
| `loadsPower` | kW | Nonnegative site demand. |
| `meterPower2` | kW | Signed meter 2 power. Meter-2 PV uses the negative direction as production. |
| `pvPower` | kW | Raw PV production, retained as an extra in FoxESS meter-2 mode. |
| `RVolt`, `RFreq` | V, Hz | Grid voltage and frequency displayed by the grid readout. |
| `generation`, `generationToday` | kWh | Nonnegative inverter generation counters, lifetime and daily respectively. Reports use counter deltas. |
| `gridConsumption`, `feedin`, `loads`, `PVEnergyTotal`, `chargeEnergyToTal`, `dischargeEnergyToTal` | kWh | Nonnegative cumulative import, export, load, PV, charge and discharge counters respectively. Preserve the case of each key. |
| `cell_mv_min`, `cell_mv_max` | mV | Lowest and highest cell voltage. The alert evaluator uses both for spread. |
| `temp_min_c`, `temp_max_c` | °C | Lowest and highest temperatures. Negative readings are valid. |
| `soh_pct`, `state_of_health` | % | State of health, 0–100. The alert evaluator reads `soh_pct`, while the battery detail UI reads `state_of_health`. |
| `max_charge_power_w`, `max_discharge_power_w` | W | Nonnegative available power limits. Zero means the corresponding limit is reached with default thresholds. |
| `balancing_cells` | cells | Nonnegative count of cells being balanced. |
| `pack_volts` | V | Nonnegative pack voltage. |
| `alert_level` | code | UI battery status, 0 OK, 1 warning, 2 fault. |
| `hw_uptime_s`, `wifi_uptime_s`, `mqtt_uptime_s` | s | Nonnegative hardware, Wi-Fi and MQTT uptime. |
| `currentFaultCount` | count | FoxESS also retains the numeric copy when it supplies a number. Alert interpretation uses the status key. |

[Alert fields](../../backend/src/domain/alert_codes.rs), [report
fields](../../backend/src/adapters/rest_api.rs), [cost counters](../../backend/src/domain/cost.rs),
[battery display](../../frontend/src/components/BatteryDetail.tsx), [flow
display](../../frontend/src/components/EnergyFlow.tsx), [grid
display](../../frontend/src/components/GridReadout.tsx).

| Text `status` key | Meaning |
| --- | --- |
| `runningState` | Inverter operating-state text. |
| `currentFault` | Fault description. The domain recognises explicit no-fault values such as `"0"`, `"normal"` and `"no fault"`. |
| `currentFaultCount` | A count encoded as text. A finite positive count signals a fault even if no description was provided. |
| `source` | Label set to `Simulated` by the demo adapter. |

[Fault semantics](../../backend/src/domain/telemetry.rs), [FoxESS
decoder](../../backend/src/adapters/foxess.rs), [simulated
source](../../backend/src/adapters/simulated.rs).

## Polling and source selection

Sites can contain multiple inverters. Each inverter and each attached battery with a source is
polled independently. The same device ID can be scoped by a different site and the battery has its
own addressing slot. Unsited devices use the internal `__orphan__` site ID. For local drivers the
supervisor waits `server.poll_ms` after a successful read, defaulting to 1,000 ms. FoxESS defaults
to 60,000 ms and floors its override at that value. Failed reads back off from the base interval,
doubling to a 15-minute cap, and reset the delay on recovery. Use bounded requests and
cancellation-safe I/O in your driver. [Supervisor](../../backend/src/app/mod.rs).

Choose a register map when Modbus holding registers already carry the values you need. Choose a
topic map when MQTT topics or JSON pointers provide them. Modbus decodes signed and unsigned 16- or
32-bit values with the high word first. MQTT can scale, offset, multiply and aggregate values or map
categorical strings. Write a custom driver when a device needs different transport, authentication,
request sequencing or decoding. [Modbus](../../backend/src/adapters/modbus.rs),
[MQTT](../../backend/src/adapters/mqtt.rs), [configuration](../configuration.md).

## Add a driver

1. Copy the structure in [the tested template](../../backend/src/adapters/template_inverter.rs). Add
   an adapter module under `backend/src/adapters/` and declare it in `adapters/mod.rs`.
2. Decode the supplied TOML table into a private Serde settings struct in `prepare_source`. Validate
   offline and return a deferred `StartSource` for connection setup or task spawning. The
   constructor receives the effective poll interval. Keep
   credentials as environment references in settings and resolve them inside the deferred
   constructor. Custom source settings are part of the admin REST config representation, so their
   persisted values must be safe to serialize.
3. Implement `TelemetrySource::read`. Normalize units and signs before constructing the sample, and
   map failure categories to `SourceErr`.
4. Add one name/function entry to `TelemetrySourceFactory::ENTRIES`. Use that name in an example
   under `config/examples/` and document its driver-specific keys. Select it with
   `[inverter.source]` or `[battery.source]`.
5. Test preparation, a representative read, error mapping and units. Use captures with identifying
   values and credentials replaced, or explicitly mark a synthetic or inferred fixture
   **unverified**. A `PROVENANCE` note should identify the source, capture or documentation and what
   was sanitized. The template uses a deliberately synthetic frame and is registered only in tests.

Register a scheduler adapter under the same source type to support automated or manual schedule
control. See the [scheduler control guide](scheduler-control.md).

[Registry](../../backend/src/adapters/registry.rs), [example-config
test](../../backend/tests/example_configs.rs).
