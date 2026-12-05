# Documentation

## Operators

| Page | Use it to |
| --- | --- |
| [Quick start](../README.md#quick-start) | Choose a distribution and start a demo or an installation. |
| [Linux and Windows service packages](../packaging/README.md) | Install and manage the native service. |
| [Docker](install/docker.md) and [macOS Docker](install/macos-docker.md) | Configure the container, network access and persistent storage. |
| [Configuration](configuration.md) | Look up settings, environment variables and config sidecars. |
| [Operations](operations.md) | Edit a deployment and manage user and network access. |
| [Upgrading](upgrading.md) | Back up, upgrade, verify or roll back an installation. |
| [Troubleshooting](troubleshooting.md) | Diagnose a symptom using service messages and API errors. |

## Dashboard users

- [User guide](user-guide.md) covers monitoring, history, automation, reports, alerts and admin screens.

## Contributors

| Page | Use it to |
| --- | --- |
| [Contributing](../CONTRIBUTING.md) and [repository instructions](../AGENTS.md) | Set up the project and prepare a change for review. |
| [Backend instructions](../backend/AGENTS.md) and [frontend instructions](../frontend/AGENTS.md) | Work within each tree's conventions and test entry points. |
| [Architecture](architecture.md) | Follow startup, polling, access decisions and control writes across layers. |
| [Code wiki](wiki/README.md) | Find source entry points and tests by module. |
| [Testing](development/testing.md) | Run the Rust, frontend and simulator suites and see what CI checks. |
| [REST API](api/openapi.yaml) and [WebSocket API](api/websocket.md) | Consult request, response and stream contracts. |
| [Inverter and BMS drivers](plugins/inverter-driver.md) | Add a telemetry adapter or register and topic mappings. |
| [Scheduler control](plugins/scheduler-control.md) | Add a scheduler adapter and preserve ownership and verification semantics. |
| [Energy providers](plugins/energy-provider.md) | Add an event provider or understand schedule admission. |
| [LLM providers](plugins/llm-provider.md) | Connect or implement a report narrator. |

## Maintainers

- [Releasing](releasing.md) covers release candidates, artifact verification and package maintenance.
- [Changelog](../CHANGELOG.md) records user-facing changes.
- [Security policy](../SECURITY.md) explains private vulnerability reporting.
