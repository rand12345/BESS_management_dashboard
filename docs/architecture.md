# Architecture

The dashboard is a Rust binary serving a React build, an Axum REST API and a WebSocket stream.
The [code wiki](wiki/README.md) maps features to sources and tests. The
[configuration reference](configuration.md) describes the operator-facing file format.

| Layer | Responsibility |
| --- | --- |
| [Domain](../backend/src/domain/) | Site and device topology, normalized telemetry, alert classification, flexibility intents and cost arithmetic. |
| [Ports](../backend/src/ports/mod.rs) | Contracts for devices, configuration, WebSocket publication, history, reports, integrations and access logging. |
| [Application](../backend/src/app/mod.rs) | Supervisor, polling, event planning, state, scheduler ownership and containment. |
| [Adapters](../backend/src/adapters/) | Configuration files, external transports, Axum, WebSocket, SQLite and InfluxDB. The [registry](../backend/src/adapters/registry.rs) maps configured types to implementations. |
| [Frontend](../frontend/src/) | Scoped navigation, telemetry and reports, plus editors for supported settings. |

## Startup and live configuration

1. The CLI resolves the main TOML, its sidecar directory and data paths. `run` loads the main
   configuration and authentication settings, or uses bundled simulation configuration when
   startup discovers no config and has no explicit config path. Demo mode installs an HTTP
   read-only guard. [CLI](../backend/src/cli.rs), [startup](../backend/src/main.rs),
   [demo guard](../backend/src/adapters/ws_api.rs).
2. Startup resolves the listener and instance mode, opens the selected history backend, seeds
   the access tracker when storage is present, and constructs the optional narrator and
   notification dispatcher. [Runtime construction](../backend/src/main.rs).
3. The `Supervisor` reconciles the initial tasks. The server then binds the listener and serves
   HTTP and WebSocket, with static files from the configured directory or the embedded UI when
   built with it. [Supervisor](../backend/src/app/mod.rs), [HTTP server](../backend/src/adapters/ws_api.rs),
   [embedded assets](../backend/src/adapters/embedded_ui.rs).

API handlers call `ConfigService` for supported main-config edits. Site, topology and model
commits validate a candidate and atomically replace the TOML before publishing the live
configuration and reconciling tasks. A failed validation or file replacement leaves the saved
config, live config and running tasks unchanged. Reconciliation keeps unchanged tasks, drops
removed tasks and builds replacements when a unit signature changes. Topology in `hello` is
assembled at WebSocket connection time. The Admin users handler
persists the allow-list, replaces live auth state and optionally syncs the upstream policy.
Hand edits of both TOML files require a restart. [Commit and reconciliation methods](../backend/src/app/mod.rs),
[WebSocket connection](../backend/src/adapters/ws_api.rs), [admin save](../backend/src/adapters/admin.rs).

## Poll units and data flow

Each poll unit identifies a site, inverter and optional separately sourced battery. The
supervisor builds units for sourced inverters and their separately sourced batteries, including
orphan inverter inventory. The unit signature includes source, referenced mapping, effective
poll cadence and alert thresholds. A poll reads the adapter and creates a timestamped snapshot
with online status. Read failures produce offline snapshots and use retry backoff. Alert
evaluation uses observed inputs and tracks which alert states it can update. [Unit construction
and polling](../backend/src/app/mod.rs), [telemetry](../backend/src/domain/telemetry.rs),
[alert evaluation](../backend/src/domain/alert_codes.rs).

```mermaid
flowchart LR
    A[Telemetry poller] --> B[Snapshot and alert evaluation]
    B --> C[HistoryStore]
    B --> D[WebSocket cache and broadcast]
    C --> E[REST history and reports]
    D --> F[Scoped dashboard clients]
```

`WsPub` caches the latest snapshot per unit and broadcasts updates. A new connection receives
scoped topology and matching cached snapshots, then live snapshots. REST supplies historical
series, site-day energy, alert history and reports. The browser combines those responses with
live readings for the fitted views. [WebSocket adapter](../backend/src/adapters/ws_api.rs),
[REST handlers](../backend/src/adapters/rest_api.rs), [browser store](../frontend/src/store.ts).

## Access model

The request guard validates Host on all requests and checks supplied Origin values for
mutations and WebSocket upgrades. Auth derives ingress from the immediate TCP peer.
`classify_ingress` tests loopback first, then configured admin CIDRs, then other addresses.
Forwarded address headers serve access tracking rather than ingress classification.
[HTTP guards](../backend/src/adapters/http_guard.rs), [ingress classifier](../backend/src/adapters/auth.rs),
[auth middleware](../backend/src/adapters/ws_api.rs).

| Context | Role and scope |
| --- | --- |
| Open mode | Admin with all sites. Demo applies its separate HTTP mutation guard. |
| Network mode, admin CIDR peer | Admin with all sites. |
| Network mode, other peer or loopback with proxy trust off | Read-only with all sites. |
| Network mode, trusted loopback and recognised identity | Site owner or read-only with listed sites or wildcard scope. The verifier checks signature, issuer, audience and expiry using cached Cloudflare signing keys. |
| Network mode, trusted loopback without a recognised identity | Read-only with empty scope. |

Handlers apply read or write scope before fetching or mutating site data. Admin routes use their
own role checks. WebSocket captures auth at handshake and filters topology, replay and live
traffic by its connection context. [Authorization](../backend/src/adapters/auth.rs),
[JWT verifier](../backend/src/adapters/cf_access.rs), [REST guards](../backend/src/adapters/rest_api.rs),
[WebSocket](../backend/src/adapters/ws_api.rs), [operator access setup](operations.md).

## Scheduler write path

```mermaid
flowchart LR
    P[Provider events] --> D[Planner and site policy]
    S[Durable event state] --> D
    D --> G[Independent write guard]
    G --> A[SchedulerControl]
    M[Authorized manual request] --> A
    A --> R[Read current groups]
    R --> W[Dispatch validated change]
    W --> V[Read back and verify]
    V --> S
    S --> C[Watchdog and money breaker]
    C --> A
```

- The planner converts permitted events to dated intents. The independent guard checks the
  inverter-local event date, expiry, bounds and mode eligibility again before an automated
  write, including confirmation for import incentives and discharge power and floor. Dry run
  gates ordinary automation writes, and a saved breaker trip blocks new automation writes.
  Auto-join controls provider commitments separately. [Event mapping](../backend/src/domain/flex.rs),
  [planner and guard](../backend/src/app/mod.rs).
- The registry selects the first controllable inverter in config order. FoxESS reads the existing
  groups, refuses conflict or ambiguity, persists a provisional receipt through the automation
  callback before dispatch, and reads back before returning a verified write. Cleanup matches
  the target and, where applicable, the observed group. Modified, ambiguous and missing groups
  have explicit outcomes. [Scheduler registry](../backend/src/adapters/registry.rs),
  [scheduler port](../backend/src/ports/scheduler.rs), [FoxESS](../backend/src/adapters/foxess.rs).
- Manual requests run through site scope, demo and shadow checks, validate the input and use the
  selected adapter independently of automation dry run. Containment has separate paths to
  remove receipt-owned groups. The watchdog checks stale ledger-owned groups and the breaker
  observes paid import, persists a trip before cleanup and retries cleanup as needed.
  [Manual routes](../backend/src/adapters/rest_api.rs), [containment](../backend/src/app/mod.rs),
  [scheduler control guide](plugins/scheduler-control.md).

## State and history

| State | Persistence and lifetime |
| --- | --- |
| Main TOML | `TomlConfig` serializes to a sibling temporary file and renames it over the destination. [TOML store](../backend/src/adapters/toml_config.rs). |
| `users.toml` | Allow-list and access settings. Admin saves sync the temporary file before rename and use private mode on Unix. [Auth store](../backend/src/adapters/auth.rs). |
| `site-secrets.toml` | Per-site Octopus keys written by the backend, with private mode on Unix. The store syncs the temporary file before rename and syncs the parent after replacement on Unix. [Secret store](../backend/src/adapters/site_secrets.rs). |
| Automation JSON | Stores event decisions and refusals, receipts, scheduler observations and breaker state. Resolved paths share one writer within the process. Writes replace the file via a unique sibling temporary. The normal JSON writer has no explicit file sync. [State store](../backend/src/app/mod.rs). |
| Live snapshots | In-process WebSocket cache. A restart repopulates it from polling. [WebSocket publisher](../backend/src/adapters/ws_api.rs). |

SQLite is the default history backend. It uses WAL and a bounded writer queue with a dedicated
thread for batch writes. Blocking readers query recorded samples and aggregates outside Tokio
workers. It also serves access audit storage and supports an online backup. The legacy
InfluxDB adapter implements history and access storage against InfluxDB 1.x. With history
disabled there are no history or audit adapters. See the [upgrade guide](upgrading.md)
for ownership of files and backup procedures. [SQLite](../backend/src/adapters/sqlite/mod.rs),
[queries](../backend/src/adapters/sqlite/queries.rs), [backup](../backend/src/adapters/sqlite/backup.rs),
[InfluxDB](../backend/src/adapters/influx.rs), [backend selection](../backend/src/main.rs).

## Concurrency and shutdown

Tokio runs HTTP, WebSocket clients, telemetry tasks and site integration tasks. Poll tasks
await a read and sleep, and dropping a replaced task aborts it. Each MQTT source owns a
background connection loop and a cache timestamped per field. A poll omits expired fields
and reports offline when no fresh readings remain. On shutdown the server signals WebSocket
clients, stops the supervisor and gives history a separate drain deadline. [Startup and shutdown](../backend/src/main.rs),
[poll task ownership](../backend/src/app/mod.rs), [MQTT](../backend/src/adapters/mqtt.rs),
[WebSocket shutdown](../backend/src/adapters/ws_api.rs).
