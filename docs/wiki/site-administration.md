# Site administration

`AdminPage` selects the admin section and loads the resources needed by each editor.
URL keys can select the plant or inverter editor. Panels use `adminApi` for mutations and
refresh their data after saving. Plant, source, model, VPP and alert rule writes use REST
handlers and the configuration service. [Admin shell](../../frontend/src/admin/AdminPage.tsx),
[client API](../../frontend/src/adminApi.ts), [REST configuration handlers](../../backend/src/adapters/rest_api.rs).

The users endpoint accepts a complete allow-list. `AuthConfig::set_users` validates the
replacement, rejects admin assignments and duplicate emails, and normalizes entries. The
handler persists `users.toml` before replacing live auth and optionally passes the email
list to `AccessPolicySync`. Sync failure leaves the local save in effect.
[User handlers](../../backend/src/adapters/admin.rs), [validation and save](../../backend/src/adapters/auth.rs),
[Cloudflare sync](../../backend/src/adapters/cf_access_admin.rs).

`AccessTracker` buffers bounded deduplication and last-seen state around the `AccessLog`
port. The sign-in handler merges configured and recently observed users with last-seen
state. It caps displayed events while querying the period for the list of identities.
[Access tracking](../../backend/src/adapters/access_tracker.rs),
[sign-in route](../../backend/src/adapters/admin.rs), [Sign-ins UI](../../frontend/src/admin/SignInsSection.tsx).

Tests cover user validation, persistence, sync failure, sign-in merging and fitted layout.
[Admin tests](../../backend/src/adapters/admin.rs), [browser tests](../../frontend/e2e/dashboard.spec.ts).
See [operations](../operations.md) for the operator workflow.
