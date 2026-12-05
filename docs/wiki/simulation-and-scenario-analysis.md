# Simulation and scenario analysis

`bess-sim` calls the production event loop helpers using a simulated clock and account,
a FoxESS adapter with injected transport, and a fake scheduler device. The simulated device
retains dateless groups and can inject faults, third-party changes and owner edits. The
harness observes the same durable event state and audit outcomes used by the live code.
[CLI](../../backend/src/bin/bess-sim.rs), [harness](../../backend/src/sim/harness.rs),
[device](../../backend/src/sim/device.rs), [clock](../../backend/src/sim/clock.rs).

```mermaid
flowchart LR
    H["Simulation::run"] --> T["octopus_tick and watchdog_tick"]
    O["SimOctopus"] --> T
    T --> F["FoxessSource"]
    F --> D["SimDevice"]
    D --> P["PhysicsState::step"]
    P --> L["Minute ledger"]
    P --> B["money_breaker_tick_with_meter"]
    B --> F
```

`PhysicsState::step` applies mode and load each minute. The `Ledger` records import,
export and attribution. The harness checks safety, retry limits, delivery and reconciled
state. Calibration fits part of the physics model against capture data, and keeps the
unresolved daily-total check as an ignored test. [Physics](../../backend/src/sim/physics.rs),
[ledger](../../backend/src/sim/ledger.rs), [invariants](../../backend/src/sim/invariants.rs),
[calibration](../../backend/src/sim/calibration.rs).

Unit and ignored scenario tests live in the harness, with fixture provenance alongside the
inputs. For scenario expectations and commands see the [testing guide](../development/testing.md#scheduler-simulator).
[Scenario tests](../../backend/src/sim/harness.rs), [fixtures](../../backend/fixtures/sim/PROVENANCE.md).
