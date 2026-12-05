# REST API and live data transport

`WsApi::router` combines the REST and admin routes, `/ws`, the health and instance endpoints
and the SPA fallback. `rest_api::api_routes` wires in configuration, history, narration and
provider state. Request guards and authorization are shared at the router, with scope checks
in handlers and the socket client. [Router](../../backend/src/adapters/ws_api.rs),
[REST](../../backend/src/adapters/rest_api.rs), [admin](../../backend/src/adapters/admin.rs).

```mermaid
flowchart LR
    Browser["React dashboard"] --> Router["WsApi::router"]
    Router --> REST["REST handlers"]
    Router --> Socket["/ws client"]
    REST -->|Configuration and event state| Supervisor["Supervisor"]
    Supervisor --> Poll["spawn_poll"]
    Poll -->|Record readings and alert transitions| History["HistoryStore"]
    REST -->|Query recorded data| History
    Poll -->|Publish Snapshot| Publisher["WsPub"]
    Publisher -->|Replay and broadcast| Socket
```

The socket sends a scoped `hello` first. The client handler subscribes to the broadcast before
reading the latest-snapshot cache, so a concurrent publication can duplicate a cached sample.
Replay is filtered against the connection's topology. Scoped live delivery filters by the
visible site IDs captured at handshake. The browser indexes incoming readings per unit and
merges points into a bounded history buffer. [Socket and publisher](../../backend/src/adapters/ws_api.rs),
[browser store](../../frontend/src/store.ts), [live history helpers](../../frontend/src/history.ts).

REST wrappers preserve separate states for ready data, unconfigured optional features and
upstream errors where a route exposes them. [Browser REST](../../frontend/src/api.ts).
Tests cover router operations, request guards, replay and frontend logic. [OpenAPI test](../../backend/tests/openapi_routes.rs),
[HTTP tests](../../backend/src/adapters/http_security_tests.rs), [browser unit tests](../../frontend/tests/logic.test.ts).
The public contracts are [REST](../api/openapi.yaml) and [WebSocket](../api/websocket.md).
