# Scheduler control

A telemetry driver can register a scheduler adapter for its inverter source type. The planner,
watchdog, money breaker, and manual schedule routes all use `SchedulerControl`. FoxESS Cloud
registers the production implementation. [Port](../../backend/src/ports/scheduler.rs),
[registry](../../backend/src/adapters/registry.rs), [FoxESS
implementation](../../backend/src/adapters/foxess.rs).

## Selection and API

The site has one scheduler target today. The registry selects the first controllable inverter in
config order. An unregistered source is monitor-only. When a site has no target, the planner logs
that it skipped the write. The WebSocket topology and REST inverter devices expose
`control_supported`, and the dashboard displays scheduler controls as unavailable for a site without
one. [Selection](../../backend/src/adapters/registry.rs), [planner](../../backend/src/app/mod.rs),
[WebSocket](../api/websocket.md), [REST](../api/openapi.yaml),
[dashboard](../../frontend/src/components/SiteDashboard.tsx).

The site-scoped endpoints keep their `foxess-settings` and `foxess-scheduler` paths for existing
clients. The handlers authorize manual actions and call the selected adapter. A deliberate manual
edit is independent of the automation’s dry-run policy. The legacy request schema still validates
FoxESS-compatible work modes and numeric bounds. [Manual
operations](../../backend/src/adapters/rest_api.rs), [request
validation](../../backend/src/adapters/foxess.rs).

## Add a scheduler adapter

1. Implement `SchedulerControl` for one physical inverter. Register a constructor in
   `SchedulerControlFactory::ENTRIES` under the same name used by its telemetry source. The
   [test-only template](../../backend/src/adapters/template_scheduler_control.rs) shows this binding
   without hardware. [Registry](../../backend/src/adapters/registry.rs).
2. Translate the inclusive local-minute intent to the device. Read the current schedule, preserve
   unrelated groups, and refuse conflicts. Persist a provisional receipt through the callback before
   dispatch. Verify by reading back, then return the verified receipt. The receipt carries the
   observed group and a target identifier for the driver and inverter.
   [Port](../../backend/src/ports/scheduler.rs), [FoxESS append and
   verification](../../backend/src/adapters/foxess.rs).
3. Implement receipt-bound cleanup and group comparison using the device’s identity rules. Keep a
   modified or ambiguous group in place and return the corresponding result. Supply normalized
   periods and live meter observations for the breaker. It uses cumulative import in kWh when
   available and import power in kW otherwise. Enable manual operations through the port if the
   adapter supports them. [Port](../../backend/src/ports/scheduler.rs),
   [containment](../../backend/src/app/mod.rs).
4. Test writes, read-back verification, conflicts, owner edits and cleanup after reopening the state
   store. The FoxESS adapter also retains its dateless group matching and implicit all-day filler
   rules. [Template integration tests](../../backend/src/app/template_provider_tests.rs), [FoxESS
   regression tests](../../backend/src/adapters/foxess.rs).