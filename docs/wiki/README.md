# Code wiki

BESS Management Dashboard is a self-hosted monitor for battery and solar installations.
The [architecture guide](../architecture.md) follows the app across layers. Use the pages
below to find module entry points, constraints and tests. For installation and dashboard
usage, start with the [documentation index](../README.md).

```mermaid
flowchart LR
    Inverter["Inverters"] --> Drivers["Device drivers"]
    Drivers -->|Telemetry| Runtime["Application runtime"]
    Runtime -->|Live snapshots| Transport["REST API and WebSocket"]
    Runtime --> History["History storage"]
    History -->|Recorded data| Transport
    Transport --> React["React dashboard"]
    Providers["Energy providers"] -->|Flexibility events| Scheduler["Scheduler control"]
    Runtime -.->|Site policy| Scheduler
    Scheduler -->|Schedule writes| Inverter
```

[Registry](../../backend/src/adapters/registry.rs), [supervisor](../../backend/src/app/mod.rs),
[transport](../../backend/src/adapters/ws_api.rs), [scheduler port](../../backend/src/ports/scheduler.rs).

| Module | Responsibility |
| --- | --- |
| [Application runtime and site configuration](application-runtime-and-site-configuration.md) | Startup composition, durable configuration and task reconciliation. |
| [Device drivers and telemetry collection](device-drivers-and-telemetry-collection.md) | Driver construction and normalized measurements. |
| [REST API and live data transport](rest-api-and-live-data-transport.md) | Axum composition, scoped stream replay and browser state. |
| [Authentication and access control](authentication-access-control-and-http-security.md) | TCP ingress, Access identity, scopes and HTTP guards. |
| [Site administration](site-administration.md) | Admin editors, allow-list updates and sign-in history. |
| [Dashboard navigation and shared interface](dashboard-navigation-and-shared-interface.md) | Routing, layout, session bootstrap and updates. |
| [Fleet and site monitoring](fleet-and-site-monitoring.md) | Live aggregation, site views and device inventory. |
| [History storage and charts](historical-telemetry-storage-and-charts.md) | Historical queries, database adapters and chart data. |
| [Alerts and device faults](alerts-and-device-faults.md) | Alert evaluation, transitions, notifications and presentation. |
| [Energy costs, tariffs and reporting](energy-costs-tariffs-and-reporting.md) | Cost ledger, pricing evidence and report aggregation. |
| [LLM providers and report narratives](llm-providers-and-report-narratives.md) | Report prompt and optional narrative adapters. |
| [Energy flexibility and provider integrations](energy-flexibility-and-provider-integrations.md) | Provider contracts, event polling, booking and Axle display. |
| [Scheduler control and automation](scheduler-control-and-automation.md) | Admission, device writes, cleanup and containment. |
| [Simulation and scenario analysis](simulation-and-scenario-analysis.md) | Offline runs through production scheduling code. |
| [Installation, service hosting and release tooling](installation-service-hosting-and-release-tooling.md) | Distribution stages, service entry points and verification. |
