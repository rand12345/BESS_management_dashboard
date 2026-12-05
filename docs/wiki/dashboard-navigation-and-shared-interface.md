# Dashboard navigation and shared interface

`main.tsx` mounts the React application and registers the production service worker.
`App` starts session detection and opens the live stream when ready. `routeScope` combines
`/api/me` and topology, then `parseRoute` resolves the view, site, tab and optional admin
selection. `formatRoute` preserves unrelated query keys such as the time range. [Entry point](../../frontend/src/main.tsx),
[shell](../../frontend/src/App.tsx), [sessions](../../frontend/src/session.ts), [routing](../../frontend/src/route.ts).

The shell and shared style rules fit the page to the viewport. `usePagedList` computes a
visible slice for lists and tables. `Sheet` provides a shared responsive detail surface.
`useSwipeTabs` gates touch navigation by viewport, gesture direction and interactive
content. `useAsync` separates refreshes of an existing identity from transitions to new data.
[Layout](../../frontend/src/index.css), [paging](../../frontend/src/components/ui/Pager.tsx),
[sheets](../../frontend/src/components/ui/Sheet.tsx), [swipe tabs](../../frontend/src/useSwipeTabs.ts),
[fetch state](../../frontend/src/hooks.ts).

The PWA build caches the app shell and static assets. The waiting-worker callback presents
the reload action, which activates the waiting worker and reloads on controller change.
[Vite PWA configuration](../../frontend/vite.config.ts), [registration](../../frontend/src/pwa.ts),
[update prompt](../../frontend/src/pwaUpdate.tsx).

See [route and gesture tests](../../frontend/tests/logic.test.ts),
[pagination tests](../../frontend/tests/pagination.test.tsx) and the [fitted viewport suite](../../frontend/e2e/dashboard.spec.ts).
See the [user guide](../user-guide.md) for navigation and installation.
