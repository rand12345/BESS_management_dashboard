# Authentication and access control

`classify_ingress` uses the TCP peer address, with loopback checked before admin CIDRs.
`AuthConfig::context` combines ingress, auth mode and an optional identity into an
`AuthContext`. Access user entries match email case-insensitively. Identity roles cannot grant
admin in network mode, and `Scope::All` can still be read-only. The same context feeds REST
scope guards and the WebSocket handshake. [Auth](../../backend/src/adapters/auth.rs),
[middleware](../../backend/src/adapters/ws_api.rs), [REST checks](../../backend/src/adapters/rest_api.rs).

For trusted loopback in network mode, `CfAccessVerifier` checks signature, algorithm, issuer,
audience and expiration, refreshing keys for an unknown signing key or stale cache. It exposes email
and optional issue time to auth and auditing. A token rejected by the verifier yields no
identity. The optional unverified email header path is intended for development.
[JWT verifier](../../backend/src/adapters/cf_access.rs), [identity resolution](../../backend/src/adapters/ws_api.rs).

`RequestPolicy` guards Host for the router and supplies Origin checks for writes and WebSocket
upgrade requests. Static responses have their own cache and content-security rules.
[Request policy](../../backend/src/adapters/http_guard.rs),
[embedded assets](../../backend/src/adapters/embedded_ui.rs).

Auth and JWT unit tests cover roles, scope and token validation. Router tests exercise invalid
Host and Origin and guarded handlers. [Auth tests](../../backend/src/adapters/auth.rs),
[verifier tests](../../backend/src/adapters/cf_access.rs), [router tests](../../backend/src/adapters/http_security_tests.rs).
See [operations](../operations.md) for deployment and [site administration](site-administration.md) for audit and allow-list writes.
