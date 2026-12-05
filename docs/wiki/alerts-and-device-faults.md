# Alerts and device faults

`evaluate_with_coverage` returns active and evaluated alert codes. Offline and stale data
are checked each time. Threshold checks run when the relevant readings are present and
usable. `detect_alert_edges` preserves previous states for conditions it could not evaluate
and emits raises and clears for observed changes. `spawn_poll` records those edges through
`HistoryStore`. [Catalogue and evaluator](../../backend/src/domain/alert_codes.rs),
[transition and poll logic](../../backend/src/app/mod.rs), [history contract](../../backend/src/ports/mod.rs).

`Telemetry::active_fault` normalizes inverter fault text and count into a displayable fault
when available. The fleet and site views use live status, while the Alerts page queries
persisted transitions through REST with filters. [Telemetry](../../backend/src/domain/telemetry.rs),
[fault badge](../../frontend/src/components/InverterFaultBadge.tsx),
[alert query](../../backend/src/adapters/rest_api.rs), [alerts page](../../frontend/src/pages/AlertsPage.tsx).

`AlertRule` and `AlertChannel` define the editable site rules. Rules are validated and stored.
Rule-trigger evaluation and delivery are stubs. The owner notification dispatcher is used by
scheduler outcomes and uses a bounded queue with a webhook sink when
configured. [Alert rules and dispatcher](../../backend/src/domain/alerts.rs),
[editor](../../frontend/src/admin/AlertsEditor.tsx), [notification callers](../../backend/src/app/mod.rs).

Tests cover missing input, alert edges, channel validation and REST filters.
[Evaluator tests](../../backend/src/domain/alert_codes.rs), [application tests](../../backend/src/app/mod.rs),
[filter tests](../../backend/src/adapters/rest_api.rs). See [operator settings](../configuration.md).
