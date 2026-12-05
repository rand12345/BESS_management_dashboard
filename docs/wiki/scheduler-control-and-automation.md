# Scheduler control and automation

`decide_octopus_tick` plans provider interactions and group intents.
`guard_automation_write` independently validates timing and mode before applying an intent.
`SchedulerControl` exposes read, append, cleanup and manual operations for the selected
inverter. The registry chooses the first supported inverter for a site.
[Planner and guard](../../backend/src/app/mod.rs), [scheduler port](../../backend/src/ports/scheduler.rs),
[registry](../../backend/src/adapters/registry.rs).

FoxESS compares local groups with inclusive end minutes. Append checks the current schedule
for conflicts, saves provisional ownership before dispatch and verifies the resulting group
on read-back. Cleanup resolves ownership using a target-bound receipt and reports ambiguity
and owner edits explicitly. `watchdog_tick` handles stale owned groups and the money breaker
uses live meter evidence to block new automated writes and trigger owned-group cleanup.
[FoxESS](../../backend/src/adapters/foxess.rs), [watchdog and breaker](../../backend/src/app/mod.rs).

The manual handler validates scope and input, then calls the adapter using its manual write
path. The browser keeps recurring groups and dated event occurrences distinct when merging
the timeline and list. [Manual API](../../backend/src/adapters/rest_api.rs),
[editor](../../frontend/src/components/SiteDashboard.tsx), [timeline helpers](../../frontend/src/automation.ts).

Tests cover admission, write verification, ambiguous groups, cleanup and breaker recovery.
[App tests](../../backend/src/app/mod.rs), [FoxESS tests](../../backend/src/adapters/foxess.rs),
[scenario tests](../../backend/src/sim/harness.rs).
See the [scheduler adapter guide](../plugins/scheduler-control.md) and [operator troubleshooting](../troubleshooting.md#scheduling).
