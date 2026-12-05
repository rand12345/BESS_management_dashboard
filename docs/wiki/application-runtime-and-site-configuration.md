# Application runtime and site configuration

`main::run` configures instance mode and creates the stores, WebSocket publisher and
`Supervisor`. `Paths::resolve` supplies the file and directory locations. `TomlConfig::parse`
joins site, inverter and battery rows by ID, preserves unassigned inverters and legacy
peripheral rows, and retains source and model configuration for adapter construction.
[Runtime](../../backend/src/main.rs), [paths](../../backend/src/cli.rs),
[TOML adapter](../../backend/src/adapters/toml_config.rs).

`Supervisor::reconcile` computes desired poll units and per-site provider tasks from a
snapshot of `AppConfig`. It compares task signatures and retains tasks whose effective inputs
match. Pollers for changed units are replaced and keep their active-alert state when a
replacement is built. An inverter without a source has no inverter poller, while its
separately sourced batteries can each have one. [Application](../../backend/src/app/mod.rs),
[configuration and service ports](../../backend/src/ports/mod.rs).

`ConfigService` exposes edits to handlers. Site, topology and model commits validate and save
a candidate before swapping live state and reconciling tasks. A failed save leaves the file,
live configuration and running tasks unchanged. Main TOML reloads at startup, while supported
API edits reconcile within the process. [Commit methods](../../backend/src/app/mod.rs),
[architecture](../architecture.md#startup-and-live-configuration).

TOML round-trip tests sit in the adapter. The example-config integration tests run the real CLI,
and the app tests include site isolation and a test provider. [TOML tests](../../backend/src/adapters/toml_config.rs),
[example tests](../../backend/tests/example_configs.rs), [site isolation](../../backend/src/app/octopus_isolation_tests.rs),
[template integration](../../backend/src/app/template_provider_tests.rs).

For settings and editing, see [configuration](../configuration.md) and [operations](../operations.md).
