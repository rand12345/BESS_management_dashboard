# Fleet and site monitoring

`DashboardPage` calls the fleet helpers with visible sites and the current snapshots.
`fleet.ts` derives site status, totals and rows from those inputs. The shell's WebSocket
status tracks the transport, while `snapshotAgeLabel` measures age independently.
[Fleet page](../../frontend/src/pages/DashboardPage.tsx), [aggregation](../../frontend/src/fleet.ts),
[snapshot age](../../frontend/src/snapshotAge.ts).

`SiteDashboard` resolves the active site from topology and dispatches to the site tab.
`SiteDetail` picks a telemetry unit and fetches matching history and site-wide grid series.
`SiteNow` renders normalized power values and flow using the latest snapshot.
`livePower` applies the display conventions for signed grid and battery values. The device
table joins REST inventory to live state by site, inverter and optional battery key.
[Site dashboard](../../frontend/src/components/SiteDashboard.tsx), [detail](../../frontend/src/components/SiteDetail.tsx),
[Now](../../frontend/src/components/SiteNow.tsx), [power helpers](../../frontend/src/siteNow.ts),
[device table](../../frontend/src/components/DeviceTable.tsx).

Fallbacks retain missing readings as missing values. Fleet and presentational logic have
unit tests, with route and layout checks in the browser suite. [Fleet tests](../../frontend/tests/fleet.test.ts),
[logic tests](../../frontend/tests/logic.test.ts), [browser tests](../../frontend/e2e/dashboard.spec.ts).
See [history and charts](historical-telemetry-storage-and-charts.md) for query behavior and the
[user guide](../user-guide.md#fleet-and-site-views) for the views.
