# Backend contributor guide

Read the [repository instructions](../AGENTS.md) for common checks. Start with the
[architecture](../docs/architecture.md) for cross-layer flows and the
[testing guide](../docs/development/testing.md) for fixtures and simulator proofs.

| Path | Responsibility |
| --- | --- |
| [src/domain/](src/domain/) | Pure topology, telemetry, alert, event and cost logic. Keep time and external state as inputs to domain decisions. |
| [src/ports/](src/ports/) | Contracts between runtime and adapters, including scheduler receipts and outcomes. |
| [src/app/](src/app/) | Supervisor, polling, event admission, containment and the historical cost ledger. |
| [src/adapters/](src/adapters/) | Drivers, registry, provider clients, persistence, Axum routes and WebSocket transport. |
| [src/main.rs](src/main.rs) and [src/cli.rs](src/cli.rs) | Startup composition and operator commands. |
| [src/sim/](src/sim/) | Offline replay of production scheduler code against a controlled clock and simulated device. |

- Preserve per-site boundaries in task reconciliation, provider credentials, snapshots, history
  and authorization. Use the registry for adapter selection, and apply site authorization on
  REST and WebSocket paths. [Registry](src/adapters/registry.rs), [auth](src/adapters/auth.rs),
  [WebSocket](src/adapters/ws_api.rs).
- Keep automation dry run and auto-join opt-in distinct from manual control and containment.
  Keep the independent write guard and refusal outcomes. Preserve unrelated groups, bind cleanup
  to the receipt and target, and verify a dispatched scheduler write by reading it back.
  [Control contract](src/ports/scheduler.rs), [application](src/app/mod.rs),
  [adapter guide](../docs/plugins/scheduler-control.md).
- Format only changed Rust lines. Add focused offline regressions alongside the affected module.
  Integration tests in [tests/](tests/) check the real CLI examples and registered HTTP routes.
  When adding a route or configuration field, update [OpenAPI](../docs/api/openapi.yaml) or the
  [configuration reference](../docs/configuration.md) and [examples](../config/examples/) as
  applicable. Use [fixture provenance](tests/fixtures/PROVENANCE.md) for captured data.

Use the toolchain selected by [rust-toolchain.toml](rust-toolchain.toml). Run these commands
from `backend/`.

```sh
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
cargo test --locked --all-features --test openapi_routes --test example_configs
cargo test --locked --all-features --bin bess-dashboard configuration_docs
```

Build the frontend first when testing the embedded UI. From `backend/` run
`cargo build --locked --release --bin bess-dashboard`. For a distributable build use
the [release procedure](../docs/releasing.md#path-remapping-and-archive-links). For development
with Vite use `cargo run --locked --no-default-features --bin bess-dashboard -- run`.
