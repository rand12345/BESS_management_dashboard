# Testing

Use Rust through rustup and Node.js 22. The [repository guide](../../AGENTS.md#build-lint-and-test)
lists the standard build and lint commands. Use the closest suite for a change and the full
relevant suite before review.

## Backend tests

Most Rust tests sit next to the code in `#[cfg(test)]` modules. Domain tests cover pure
arithmetic and decisions. Adapter tests exercise decoding, HTTP contracts and persistence
offline, including SQLite with temporary databases. App tests exercise orchestration, policy,
retry and ownership. [Domain](../../backend/src/domain/), [adapters](../../backend/src/adapters/),
[application](../../backend/src/app/mod.rs), [history contract](../../backend/src/adapters/history_contract.rs).

| Coverage | Test |
| --- | --- |
| OpenAPI operations | [openapi_routes.rs](../../backend/tests/openapi_routes.rs) compares operations in [openapi.yaml](../api/openapi.yaml) with registrations in the WebSocket, REST and admin routers. |
| Configuration reference | [configuration_docs.rs](../../backend/src/adapters/configuration_docs.rs) checks that the reference names Serde configuration fields and includes keys for tagged variants. |
| Example configs | [example_configs.rs](../../backend/tests/example_configs.rs) overlays fragments on the simulation example, accounts for environment references and runs the real CLI `check-config` on the resulting inputs. It also checks diagnostics for unknown source types and providers without a scheduler target. |

From `backend/`, run the suite and the focused documentation checks as separate commands.
`configuration_docs` is a test-name filter. The route and example integration tests run
without that filter.

```sh
cargo test --locked --all-features
cargo test --locked --all-features --test openapi_routes --test example_configs
cargo test --locked --all-features --bin bess-dashboard configuration_docs
```

Use sanitised captures for third-party fixtures, preserving response shape while replacing site,
device, account and event identifiers. Record provenance beside the fixtures, including which
parts are synthetic or unverified. Keep expected results separate from recorded inputs. The
cost suite uses [cost fixtures](../../backend/tests/fixtures/PROVENANCE.md), and the simulator
has [its own capture inventory](../../backend/fixtures/sim/PROVENANCE.md). See also the
[repository fixture rules](../../AGENTS.md#hard-rules).

## Scheduler simulator

`bess-sim` compiles the production domain, app, ports and adapter modules. The harness drives
production event, watchdog and breaker ticks using a minute clock, a simulated Octopus account,
and a FoxESS adapter routed to a simulated device. It uses durable event state and in-memory
history for audits, and can inject lost acknowledgements, outages, owner edits and external
schedule replacement. This harness is separate from the dashboard's demo telemetry source.
[Simulator binary](../../backend/src/bin/bess-sim.rs), [harness](../../backend/src/sim/harness.rs),
[clock](../../backend/src/sim/clock.rs), [device](../../backend/src/sim/device.rs),
[demo source](../../backend/src/adapters/simulated.rs).

### Scenarios

| Argument | What the scenario checks |
| --- | --- |
| `s1` | Replay of captured conditions. A funded booking runs on the local event day, delivers for at least 90% of the tested hour and cleans up. |
| `s2` | Repeated explicit provider refusals stay within mutation limits and produce refusal outcomes without being counted as failed polls. |
| `s3` | At the autumn clock change, an owner group in the repeated hour blocks the attempted schedule with a typed conflict. |
| `s3_dst_without_overnight_group` | At the spring clock change, a schedule on the skipped-hour day can apply without the overnight owner group. |
| `s4` | Switching from dry run to live can still apply and clean up a prebooked event. |
| `s5` | Restart and a lost write acknowledgement exercise durable deduplication and adoption of an already present identical group. |
| `s6` | Injected offline and timeout errors produce bounded attempts, explicit unreachable outcomes and cleanup retries after recovery. |
| `s7` | Third-party removal and restoration, owner edit and continued absence exercise removed, skipped-owner-edited and already-absent cleanup outcomes. Terminal handoffs avoid rewriting the group. |
| `s8` | Ten seeded 30-day comparisons cover clock changes, restarts, event mixes and faults, comparing `no_action` and `force_discharge` for turn-downs with independent no-automation runs. |
| `s9` | Dry-run-to-live switches before the event exercise the 90% delivery gate. Switching during the event yields partial delivery. Staying in dry run yields zero scheduler writes. |

[Scenario inputs, runs and assertions](../../backend/src/sim/harness.rs).

### Invariants and economics

| Invariant | Checked behaviour |
| --- | --- |
| INV-1, INV-6 | Identified automation groups exist on their event's local date and are gone after its local-day deadline. |
| INV-2, INV-3 | Event ForceCharge avoids paid import and never overlaps a demand turn-down. |
| INV-4 | Automation writes preserve owner groups. |
| INV-5 | Each event stays at or below six mutation attempts in any rolling 24 hours and 50 total. |
| INV-7 | Simulated automation makes zero device writes during dry run. |
| INV-8 | For joined events with a group intent and writes enabled by event start, the intended mode runs for at least 90% of the simulated minutes. Owner conflict, Axle displacement, device unreachability and breaker intervention have separate report classifications. |
| INV-9 | ForceDischarge keeps simulated SoC within one percentage point of the configured floor. |
| INV-10 | Persisted event state agrees with the running store after a tick. Scenario-specific checks also record failures in expected restart adoption and owner edits. |

[Invariant collection](../../backend/src/sim/invariants.rs), [assertions and classification](../../backend/src/sim/harness.rs).

The physics model applies PV and household load, battery mode, power limits, efficiency, SoC
and mode-start latency per minute. The ledger records minute import, export, tariff, mode and
group provenance. The harness uses the shared event credit rule and compares the simulation
with a no-automation run. The regular scenario reports compare 48 and 90 kWh capacities.
The calibration test fits charge efficiency and latency to one captured hour, then checks
hourly import, a ForceDischarge validation hour and SoC error. The daily-total gate is ignored
because coarse SoC and telemetry do not resolve capacity. [Physics](../../backend/src/sim/physics.rs),
[ledger](../../backend/src/sim/ledger.rs), [calibration](../../backend/src/sim/calibration.rs),
[replay data](../../backend/fixtures/sim/README.md).

### Run the simulator and soak

From `backend/`, run `cargo run --locked --release --bin bess-sim -- s1` or use `all` to
run all scenarios. Reports go under `target/sim-reports/`.

| Variable | Effect |
| --- | --- |
| `BESS_SIM_CONFIG` | Selects a main TOML for the simulation. The default is the bundled simulator fixture. |
| `BESS_SIM_SITE` | Selects the Octopus site when the simulation config has several candidates. |
| `BESS_SIM_CAPACITY_KWH` | Sets the S8 CLI report capacity in kWh, defaults to 48 and must be finite and positive. |
| `BESS_SOAK_SHARD` | Selects seeds for the ignored 10-seed S8 test. With `index/count`, it selects seeds whose remainder modulo count is index. Unset runs all ten seeds. CI uses five two-seed shards. |

```sh
BESS_SOAK_SHARD=0/5 cargo test --locked --release --all-features --bin bess-dashboard -- --ignored --exact --show-output sim::harness::tests::s8_ten_seed_thirty_day_soak_has_no_invariant_violation
cargo test --locked --release --all-features --bin bess-dashboard -- --ignored --exact sim::harness::tests::s8_extended_fifty_seed_thirty_day_soak_has_no_invariant_violation
```

[Simulator CLI](../../backend/src/bin/bess-sim.rs), [scenario runners and ignored tests](../../backend/src/sim/harness.rs),
[CI soak job](../../.github/workflows/ci.yml).

## Frontend tests

From `frontend/`, run `npm test` for Vitest. [Logic tests](../../frontend/tests/logic.test.ts)
exercise URL, time and application logic, [fleet tests](../../frontend/tests/fleet.test.ts)
cover aggregation, and [pagination tests](../../frontend/tests/pagination.test.tsx) exercise
fitted lists.

After building the UI and the backend release binary, install Chromium with
`npx playwright install chromium` and run `npm run test:e2e`. The server launcher starts the
embedded UI in demo mode with isolated paths and a free loopback port. Playwright checks
navigation, interactions and fitted layouts under Chromium in `desktop` (1440 × 900),
`short-desktop` (1280 × 720) and `mobile` (390 × 844 with touch).
[Projects](../../frontend/playwright.config.ts), [server launcher](../../frontend/e2e/start-server.mjs),
[browser test suite](../../frontend/e2e/dashboard.spec.ts).

## Smoke tests and CI

From the repository root, run `bash scripts/smoke.sh backend/target/release/bess-dashboard` on
Unix or `./scripts/smoke.ps1 -Binary backend/target/release/bess-dashboard.exe` on Windows.
The scripts start a demo and verify HTTP health, embedded assets and read-only behaviour.
The Unix script also supports `--url` against a running demo. Windows CI passes `-TestService`
to exercise native service hosting. [Unix smoke](../../scripts/smoke.sh),
[Windows smoke](../../scripts/smoke.ps1).

| CI job | Coverage |
| --- | --- |
| `pii-gate` | History-scoped privacy scan for the tested commit, PII gate regression tests, binary-path and archive-link script tests, and offline link checks. |
| `rust`, `soak` | Clippy, all-feature tests and rustdoc on the Rust matrix, plus the release-mode S8 shard matrix. |
| `frontend` | Clean Node install, lint, type check, Vitest and production UI build. |
| `smoke`, `e2e` | Build the binary with the UI, smoke-test it on the platform matrix, then run all Chromium projects against the Linux artifact. |
| `docker`, `install-linux` | Smoke and backup checks for the built container, and installer testing in a Linux container. |

[CI workflow](../../.github/workflows/ci.yml), [release archive verification](../releasing.md#verify-a-candidate).
