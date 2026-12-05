# Frontend contributor guide

Read the [repository instructions](../AGENTS.md) for common checks. Use the
[dashboard guide](../docs/user-guide.md) for the user-facing controls and the
[testing guide](../docs/development/testing.md#frontend-tests) for browser coverage.

| Path | Responsibility |
| --- | --- |
| [src/App.tsx](src/App.tsx), [src/route.ts](src/route.ts), [src/session.ts](src/session.ts) | Dashboard shell, scoped URLs, Access session and navigation. |
| [src/api.ts](src/api.ts), [src/adminApi.ts](src/adminApi.ts), [src/store.ts](src/store.ts) | REST requests and live WebSocket state. |
| [src/pages/](src/pages/), [src/components/](src/components/), [src/admin/](src/admin/) | Fleet, site, reports, alerts, automation and administration. |
| [src/components/ui/](src/components/ui/), [src/theme.ts](src/theme.ts), [src/index.css](src/index.css) | Shared pagination, sheets, chart presentation, layout and theme. |
| [vite.config.ts](vite.config.ts), [src/pwa.ts](src/pwa.ts) | Dev proxy, production build and PWA registration. |

- Keep page and region content fitted to the viewport. Use pagination and shared sheets.
  Verify overflow at all three Playwright sizes and preserve keyboard and touch interaction
  when changing custom controls. [Pager](src/components/ui/Pager.tsx),
  [swipe handling](src/useSwipeTabs.ts), [browser tests](e2e/dashboard.spec.ts).
- Preserve scoping through URL navigation, API reads and mutation affordances. Keep
  site and range query keys independent. The server authorizes writes. Preserve distinct
  session, connection, freshness, loading and error states. [Routes](src/route.ts),
  [range URL](src/useUrlTimeRange.ts), [session](src/session.ts), [snapshot age](src/snapshotAge.ts).
- Preserve unknown measurements as gaps or unavailable values. Use shared helpers for
  power signs, freshness and time ranges. Keep diagnostics restricted to the role that receives
  them. [Telemetry types](src/types.ts), [fleet](src/fleet.ts), [chart math](src/components/ui/chartMath.ts),
  [automation view](src/components/AutomationView.tsx).

Use Node.js 22 and run these commands from `frontend/`.

```sh
npm ci
npm run lint
npm run typecheck
npm test
npm run build
npx playwright install chromium
```

Use `npm run dev` with the backend development server from
[backend/AGENTS.md](../backend/AGENTS.md). Vitest tests live in [tests/](tests/).
For browser tests, build `bess-dashboard` in release mode after building the UI.
Then run `npm run test:e2e` from `frontend/`. Playwright starts that release binary
against isolated demo paths. [Playwright configuration](playwright.config.ts),
[server launcher](e2e/start-server.mjs).
