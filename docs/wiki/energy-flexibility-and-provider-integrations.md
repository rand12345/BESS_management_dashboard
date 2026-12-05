# Energy flexibility and provider integrations

A site selects one configured energy provider. `EnergyProviderFactory` builds the adapter
behind `EnergyProvider` and its discovered-event, mutation and cost-input interfaces.
`FlexEvent` separates safety class, participation and upstream confirmation. The supervisor's
per-site task updates the event view and stores booking decisions and coded refusals.
[Provider registry](../../backend/src/adapters/registry.rs), [provider port](../../backend/src/ports/mod.rs),
[event domain](../../backend/src/domain/flex.rs), [application](../../backend/src/app/mod.rs).

The Octopus adapter combines Saving Sessions and Free Electricity inputs. It classifies explicit
upstream refusals separately from transient failures. The integration routes handle credential
validation and persist replacement keys in the sidecar, and the provider loop uses the
site's effective key. [Octopus adapter](../../backend/src/adapters/octopus.rs),
[integration routes](../../backend/src/adapters/octopus_integration.rs),
[secret store](../../backend/src/adapters/site_secrets.rs).

Axle uses the read-only `AxleEventSource` port. The REST route reads the event feed and the
browser merges its events into the automation display. The scheduler acts on the site's
configured flexibility provider and policy. [Axle](../../backend/src/adapters/axle.rs),
[provider API](../../backend/src/adapters/rest_api.rs), [automation merge](../../frontend/src/automation.ts).

Tests cover response parsing, credential replacement, policy, site isolation and template
provider dispatch. [Octopus tests](../../backend/src/adapters/octopus.rs),
[integration tests](../../backend/src/adapters/octopus_integration_tests.rs),
[site isolation tests](../../backend/src/app/octopus_isolation_tests.rs),
[template tests](../../backend/src/app/template_provider_tests.rs).
See [energy provider setup and extension](../plugins/energy-provider.md).
