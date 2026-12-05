# BESS Management Dashboard contributor guide

Start with the [documentation index](docs/README.md). Follow the scoped [backend guide](backend/AGENTS.md)
or [frontend guide](frontend/AGENTS.md) when working in those trees.

## Project map

| Path | Responsibility |
| --- | --- |
| [backend/src/domain/](backend/src/domain/) | Topology, telemetry, alerts, cost and scheduling rules. Keep domain logic free of I/O. |
| [backend/src/ports/](backend/src/ports/) | Traits and shared contracts used by the application. |
| [backend/src/adapters/](backend/src/adapters/) | Implement ports for devices, external APIs, persistence, HTTP and WebSocket. The registry selects drivers. |
| [backend/src/app/](backend/src/app/) | Wire ports into polling, reporting and automation use cases. Keep transport details in the adapters. The binary entry point constructs the runtime. |
| [frontend/src/](frontend/src/) | React UI. Vitest tests are in [frontend/tests/](frontend/tests/), and Playwright tests are in [frontend/e2e/](frontend/e2e/). |
| [config/examples/](config/examples/), [docs/](docs/), [packaging/](packaging/), [scripts/](scripts/) | Sample TOML, public reference material, installers and repository checks. |
| [docs/operations.md](docs/operations.md), [docs/upgrading.md](docs/upgrading.md) | Configuration editing, access, upgrades and rollback for operators. |

## Build, lint and test

Use Node.js 22 and rustup. From `frontend/`, install, lint, type-check, test and build the UI.

```sh
npm ci
npm run lint
npm run typecheck
npm test
npm run build
npx playwright install chromium
```

Build the UI before the release binary so the binary embeds it. Run these commands from `backend/`, where [rust-toolchain.toml](backend/rust-toolchain.toml) selects stable Rust.

```sh
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
cargo build --locked --release --bin bess-dashboard
```

Long soak tests are marked `#[ignore]`. From `backend/`, run `cargo test --release -- --ignored <name>`. The 30-day soak runs all 10 seeds by default. Set `BESS_SOAK_SHARD=<index>/<count>` to select seeds whose remainder modulo `count` equals `index`. CI runs five two-seed shards. For example, `BESS_SOAK_SHARD=0/5` selects seeds 0 and 5.

Run `npm run test:e2e` from `frontend/`. Playwright starts the release binary in demo mode on a free loopback port. From the repository root, run `bash scripts/smoke.sh backend/target/release/bess-dashboard` on Unix or `./scripts/smoke.ps1 -Binary backend/target/release/bess-dashboard.exe` in PowerShell.

## Development and demo mode

From `backend/`, run `cargo run --locked --no-default-features --bin bess-dashboard -- run`. From `frontend/` in another terminal, run `npm run dev` and open <http://127.0.0.1:5173>. Vite proxies `/api` and `/ws` to `http://127.0.0.1:8080` by default. Set `BESS_BACKEND_URL` for a different backend origin.

Demo mode starts automatically when no explicit or discovered config exists. From `backend/`, use an empty config directory and an isolated data directory to run the release build on Unix.

```sh
mkdir -p target/demo
BESS_CONFIG_DIR=target/demo ./target/release/bess-dashboard --data-dir target/demo/data --bind 127.0.0.1:8080 run
```

Start from a directory with no `config.toml` and leave `BESS_CONFIG` unset. Open <http://127.0.0.1:8080>. For docs screenshots, build the release binary, install Chromium as above, then run `node scripts/screenshots.mjs` from the root with ExifTool installed.

## Hard rules

- Keep real configurations, secrets, serials, addresses, IPs and personal data out of commits, logs, fixtures and screenshots. Use `${ENV_VAR}` references for secrets and reserved example addresses for fixtures.
- Build distributable binaries through `scripts/release-rustflags.sh` to remap build paths, then run `bash scripts/check-binary-paths.sh <binary>` before packaging.
- Use real third-party API captures with identifying values replaced, or clearly mark fixtures as unverified. Record provenance alongside the fixture. [Fixture examples](backend/tests/fixtures/PROVENANCE.md).
- Preserve `dry_run = true` and `auto_join = false` defaults. Never weaken scheduler interlocks without tests. Refuse unsafe, conflicting or ambiguous operations before writing, keep unrelated schedule groups intact and preserve explicit refusal results. [Scheduler control](docs/plugins/scheduler-control.md), [event admission](docs/plugins/energy-provider.md#schedule-admission).
- Format only the Rust lines you touch. The crate has existing rustfmt differences and CI omits `cargo fmt --check`. Avoid crate-wide formatting churn.
- Keep the UI fitted to the viewport with no page or region scrolling. Use pagination for overflow and run the desktop, short-desktop and mobile e2e projects. [Fitted-page tests](frontend/e2e/dashboard.spec.ts).

## Extend a driver or provider

Follow the [inverter driver guide](docs/plugins/inverter-driver.md#add-a-driver), [energy provider guide](docs/plugins/energy-provider.md#template-walkthrough) or [LLM provider guide](docs/plugins/llm-provider.md). Register the adapter, supply a sanitized configuration example where applicable, and cover it with offline tests. Use the [scheduler guide](docs/plugins/scheduler-control.md#add-a-scheduler-adapter) for control support.

## Definition of done

- Add regression tests for behavior changes and run the affected suites. The full Rust, Vitest and Playwright suites pass.
- Run the PII gate and offline link checker from the root. Install `gitleaks` and `exiftool` for a full local scan. The gate accepts contributors’ public commit emails by default. The pre-commit hook checks staged content and the next commit’s author and committer names and emails, the commit-msg hook checks its message, and the pre-push hook checks commit history and annotated tags in scope. See [PII checks](CONTRIBUTING.md#pii-checks) for scope and hook setup.
- For the maintainer’s full history audit, set `PII_DENYLIST` to the path of the private denylist and run `bash scripts/pii-gate.sh --history --strict-identities`. Keep the denylist contents outside the repository. Use `--range <git-rev-range>` to restrict a history audit. CI checks history reachable from the tested `HEAD`.
- Introduce no Clippy warnings. For route changes, update the API docs and [openapi.yaml](docs/api/openapi.yaml). For configuration changes, update [docs/configuration.md](docs/configuration.md) and affected [example configs](config/examples/). Tests enforce route and configuration documentation coverage.
- Follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/) for commit subjects and PR titles, such as `fix: preserve SQLite history during backup`. Explain the change and list verification in the PR. Add a user-facing entry to the unreleased section of [CHANGELOG.md](CHANGELOG.md) for behavior changes.

```sh
bash scripts/pii-gate.sh --tree
bash scripts/check-links.sh
bash scripts/install-hooks.sh
```
