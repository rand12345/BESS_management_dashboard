# Energy providers

Energy providers translate a site’s utility programme into flexibility events. The dashboard applies
the site policy, and a registered scheduler adapter handles device control. A provider can implement
event discovery alone. [Provider port](../../backend/src/ports/mod.rs),
[registry](../../backend/src/adapters/registry.rs), [planner](../../backend/src/app/mod.rs).

- [Configuration](#configuration)
- [Event and account contracts](#event-and-account-contracts)
- [Schedule admission](#schedule-admission)
- [Template walkthrough](#template-walkthrough)
- [Tariffs and read-only integrations](#tariffs-and-read-only-integrations)

## Configuration

Configure one provider in `[[site.energy_provider]]`. Its `type` selects a registry entry. Shared
settings include the action map, inverter timezone, power and SoC bounds, and durable state path.
Provider-specific keys sit in the same table. `[site.octopus]` is an alias for a single `type =
"octopus"` provider, including account setup and credential resolution. Both spellings survive
config saves. `check-config` checks provider settings offline, lists registered types for unknown
names, and warns when a site has no controllable inverter.
[Example](../../config/examples/energy-provider-generic.toml), [alias
example](../../config/examples/octopus.toml), [configuration
reference](../configuration.md#energy-integrations), [TOML
loader](../../backend/src/adapters/toml_config.rs), [CLI](../../backend/src/cli.rs).

`dry_run` defaults to `true` and suppresses ordinary automated schedule mutations. `auto_join`
defaults to `false` and independently governs account commitments. Octopus can join or spend tokens
while dry-run is active if auto-join is enabled. The watchdog and breaker can still remove a
previously written, receipt-owned group for containment. [Policy](../../backend/src/domain/flex.rs),
[execution and containment](../../backend/src/app/mod.rs).

## Event and account contracts

Implement `EnergyProvider::events()` and use stable event codes, the registered name as
`FlexEvent.provider`, and UTC Unix millisecond timestamps with exclusive ends. Set
`upstream_confirmed` from the latest upstream evidence. A successful local join or booking can set
`joined`. Confirmation of a Weekend Happy Hour must still come from an upstream observation of the
booking. Octopus Free Electricity is confirmed by the listing itself. Existing Octopus kinds and
legacy confirmation fields keep their wire names. [Provider port](../../backend/src/ports/mod.rs),
[event model](../../backend/src/domain/flex.rs), [Octopus
decoding](../../backend/src/adapters/octopus.rs).

Declare the capabilities the adapter implements. A generic event uses `join` when `requires_join` is
set. With booking support and no join requirement, the planner can book future events with available
or low capacity and waits for confirmation before scheduling. With neither capability, the account
stays untouched. Octopus keeps its per-event participation rules, including the local-week Happy
Hour booking budget and the pre-start deadline for Saving Session joins. Sanitize errors and supply
a refusal code only for an explicit upstream rejection.
[Capabilities](../../backend/src/ports/mod.rs), [planning and refusal
backoff](../../backend/src/app/mod.rs).

## Schedule admission

| Kind | Default action | Safety classification |
| --- | --- | --- |
| `import_incentive` | `force_charge` | Charge requires current upstream confirmation. |
| `export_incentive` | `no_action` | Export incentive. |
| `demand_turn_down` | `no_action` | Force-charge is refused. |
| `demand_turn_up` | `no_action` | Demand increase without an import incentive. |

The live guard only admits force-charge for a confirmed import incentive. Force-discharge requires
both positive discharge power and a floor SoC. Groups use inverter-local time and can be applied
only on the event’s local date while it is unexpired. Cross-midnight windows are refused. Generic
event bounds are rounded inward to whole minutes. The charge duration for a Happy Hour or generic
import incentive is capped when charge power and an import cap are configured. [Safety classes and
intent mapping](../../backend/src/domain/flex.rs), [planner and independent write
guard](../../backend/src/app/mod.rs).

The breaker counts generic import as paid because confirmation alone supplies no evidence of billing
credit. Existing Octopus Free Electricity and confirmed Happy Hour credit rules still apply. A trip
is sticky and cleanup is receipt-bound. [Credit rules](../../backend/src/domain/flex.rs), [money
breaker](../../backend/src/app/mod.rs), [scheduler adapter contract](scheduler-control.md).

## Template walkthrough

1. Start with the [synthetic template
   adapter](../../backend/src/adapters/template_energy_provider.rs). It emits a generic import
   incentive and demand turn-down with configurable confirmation. Its settings specify
   `import_start_ms`, `turn_down_start_ms`, a positive `duration_ms`, and an optional `confirmed`
   flag. The feature build accepts dry-run use of the synthetic provider.
2. Parse and validate settings with no external calls. Implement the asynchronous fetch and any
   supported account operations. Resolve environment references at runtime using site-scoped
   context. Register the stable name, constructor and offline validator in
   `EnergyProviderFactory::ENTRIES`. [Registry](../../backend/src/adapters/registry.rs).
3. Exercise the adapter with the scheduler template using `cargo test --features plugin-template
   template_provider` from `backend/`. The tests drive the production tick and cover local-day
   admission, unconfirmed and cross-midnight imports, turn-down and discharge limits, dry-run,
   startup cleanup, and monitor-only sites. [Provider
   tests](../../backend/src/app/template_provider_tests.rs), [scheduler
   template](../../backend/src/adapters/template_scheduler_control.rs).

## Tariffs and read-only integrations

Set `has_tariffs` to supply rates and billed half-hour consumption to the cost ledger through
`cost_inputs`. The ledger uses meter data when available and can fill gaps from observed counter
deltas. Octopus supplies site-scoped tariff data and cached token credits. Reports use persisted
rates and expose pricing coverage. [Octopus tariff
adapter](../../backend/src/adapters/cost_octopus.rs),
[ledger](../../backend/src/app/cost_ledger.rs), [aggregation](../../backend/src/domain/cost.rs).

Axle uses a separate read-only event port and its own scheduling integration. The dashboard caches
its event projection for 60 seconds. [Axle port](../../backend/src/ports/mod.rs), [Axle
adapter](../../backend/src/adapters/axle.rs), [REST
projection](../../backend/src/adapters/rest_api.rs).