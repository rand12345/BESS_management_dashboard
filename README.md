# BESS Management Dashboard

[![CI](https://github.com/rand12345/BESS_management_dashboard/actions/workflows/ci.yml/badge.svg)](https://github.com/rand12345/BESS_management_dashboard/actions/workflows/ci.yml)
[![Release](https://github.com/rand12345/BESS_management_dashboard/actions/workflows/release.yml/badge.svg)](https://github.com/rand12345/BESS_management_dashboard/releases)

BESS Management Dashboard is a self-hosted web dashboard for monitoring battery energy storage and solar installations and controlling supported inverter schedulers. A single Rust executable serves the embedded UI and API, stores history in SQLite by default, and can start a read-only demo with simulated telemetry.

- Fleet overview and per-site views for multiple installations
- Live inverter and battery telemetry over WebSocket
- Historical power charts, energy totals, and device alerts
- Flexibility event monitoring and policy-driven scheduling on supported hardware
- Energy cost reports with optional AI-generated narratives
- Role-based access with site-scoped owners and read-only viewers in network mode

![Fleet overview showing two simulated sites](docs/images/fleet.png)

The fleet screenshot adds a second simulated site to the demo for the capture.

![Site dashboard showing live power, battery state of charge, and energy flow](docs/images/site.png)

## Quick start

Open <http://127.0.0.1:8080> after starting the dashboard. If no configuration exists, `run` starts the read-only demo.

### Docker on Linux and macOS

From a source checkout with Docker and Compose installed, start the dashboard.

```sh
docker compose up -d --build dashboard
```

The [Docker guide](docs/install/docker.md) covers released images, permissions, and upgrades. There is **no native macOS release binary**. On a Mac, use Docker and follow the [macOS Docker guide](docs/install/macos-docker.md).

### Linux binary

Download and verify the Linux x86-64 or ARM64 archive from [GitHub Releases](https://github.com/rand12345/BESS_management_dashboard/releases). Extract it and run the binary from the archive directory.

```sh
./bess-dashboard run
```

For a systemd or per-user installation, see the [native installation guide](packaging/README.md#linux).

### Windows binary and service

Download and verify the Windows x86-64 ZIP from [GitHub Releases](https://github.com/rand12345/BESS_management_dashboard/releases). Extract it and run the binary from the archive directory.

```powershell
.\bess-dashboard.exe run
```

For an automatic service, stop the foreground process and run the installer from an elevated PowerShell 7.4 or newer. See the [Windows installation guide](packaging/README.md#windows) for service paths and upgrades.

```powershell
.\packaging\windows\install.ps1
Get-Service bess-dashboard
```

### Build from source

Install Node.js 22 and stable Rust through rustup. From the repository root, build the UI before the executable. This also works for contributors building locally on macOS. On Windows, run `target/release/bess-dashboard.exe` from `backend/`.

```sh
npm --prefix frontend ci
npm --prefix frontend run build
cd backend
cargo build --locked --release --bin bess-dashboard
./target/release/bess-dashboard run
```

## Configuration

Use `bess-dashboard paths` to find the config and data directories, `bess-dashboard init` to generate a starter config and `.env.example`, and `bess-dashboard check-config` to validate your changes. See the [example configs](config/examples/) and the [configuration reference](docs/configuration.md). Put secrets in a private `.env` file and reference them as `${ENV_VAR}` in TOML. Compose and the Linux systemd unit load their documented `.env` files. For a standalone process, export the variables before starting it.

Use the [operations guide](docs/operations.md) to edit settings and manage access. Follow the
[upgrade guide](docs/upgrading.md) when replacing an existing installation.

See the [documentation index](docs/README.md) for the dashboard user guide, troubleshooting,
contributor reference and release procedures.

## Security and control

The native binary binds to localhost by default and auth is off by default (`mode = "open"`). Compose publishes to host loopback. Before exposing the dashboard to an untrusted network, enable `[auth] mode = "network"`, configure access, and put it behind a reverse proxy with TLS. See the [auth settings](docs/configuration.md#sidecar-files) and [Docker access notes](docs/install/docker.md#network-access).

Control features can write to real inverter schedulers. Flex automation defaults to `dry_run = true` and `auto_join = false`. Manual scheduler edits are independent of `dry_run`. You are responsible for verifying schedules, equipment limits, tariffs, and provider terms before enabling live control. The software is provided as is under the project licences.

## Back up SQLite in Docker

Run the backup against the running dashboard, then copy the snapshot out of the named data volume.

```sh
docker compose exec dashboard bess-dashboard backup --to /data/backup.db
docker compose cp dashboard:/data/backup.db ./
```

The backup command refuses an existing destination unless you pass `--force`. Restore by stopping the dashboard, copying the snapshot into the volume as the history database, and starting the dashboard again. Follow the [restore commands](docs/install/docker.md#restore-sqlite). **Never open the live database from the host or put it on a network or shared folder.**

## Supported hardware and providers

| Hardware or provider | Support |
| --- | --- |
| FoxESS Cloud | Inverter and battery telemetry, plus scheduler control |
| Modbus TCP | Telemetry from devices with a configured register map |
| MQTT | Telemetry from devices with a configured topic map |
| Built-in simulator | Local telemetry for demo and development |
| Octopus Energy | Flex events, account operations, tariffs and billed consumption |
| Axle Energy | Read-only VPP event listing |
| Ollama, OpenAI-compatible servers, Anthropic | Optional cost-report narratives |

Driver documentation and tested device mappings are welcome. See the [inverter and BMS driver guide](docs/plugins/inverter-driver.md), [scheduler control guide](docs/plugins/scheduler-control.md), [energy provider guide](docs/plugins/energy-provider.md), and [LLM provider guide](docs/plugins/llm-provider.md).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md), [AGENTS.md](AGENTS.md), the [REST API spec](docs/api/openapi.yaml), and the [WebSocket API guide](docs/api/websocket.md).

Choose either the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE).
