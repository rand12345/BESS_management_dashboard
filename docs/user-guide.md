# Dashboard user guide

Use the section rail on desktop or the navigation and user menu on mobile to open **Fleet**,
**Site**, **Alerts**, **Reports** or **Admin**. The header site selector switches to **Now** for
the selected site. When your scope has exactly one site, **Now** is the landing page and Fleet
is hidden. The user menu shows your identity and role and switches the colour theme.
[Application shell](../frontend/src/App.tsx), [route handling](../frontend/src/route.ts).

## Links and time ranges

| Query keys | Example and behaviour |
| --- | --- |
| `site`, `tab` | `/?site=example-site&tab=history` opens History for that site if it is in your scope. The tab values are `now`, `automation`, `history`, `devices` and `octopus`. An omitted or unknown tab defaults to Now. An out-of-scope site goes to the landing view, with a Not found view for an Octopus deep link. |
| `view` | `/?view=alerts` and `/?view=reports` open their sections. `/?view=admin&section=plants` opens an admin section for an administrator. |
| `from`, `to` | Append `&from=now-6h&to=now` to a History link for a moving window, or use two Unix millisecond timestamps for a fixed window. Invalid, mixed or reversed bounds fall back to the default. Site and tab navigation preserves the range keys. |

[Route parsing](../frontend/src/route.ts), [range URL handling](../frontend/src/useUrlTimeRange.ts),
[time expressions](../frontend/src/timeRange.ts).

## Fleet and site views

![Fleet overview with simulated sites](images/fleet.png)

Fleet shows online status, solar, inverter and grid power and battery state of charge for each
visible site. On desktop, select a column heading to sort or a row to open the site. On mobile,
select a site card. Use the pager to reach more sites.
[Fleet page](../frontend/src/pages/DashboardPage.tsx), [fleet aggregation](../frontend/src/fleet.ts).

![Site dashboard with simulated telemetry](images/site.png)

| Tab | What you can do |
| --- | --- |
| **Now** | Read current solar, home, grid and battery values and follow the live energy flow. The diagrams distinguish grid import and export and battery charge and discharge. Check today's energy totals and the recent power chart. Choose a telemetry unit where the site has several. |
| **History** | Review Power, Battery, Grid or Cells when their readings are available. The initial range is the last 24 hours. Open the time control for quick ranges, relative expressions or fixed dates. Use refresh, an auto-refresh interval or zoom out. Missing samples appear as gaps. |
| **Devices** | Filter the site's inverter and battery inventory. Open a row for details such as communication status, state of charge and data age. |
| **Automation** | Review scheduler groups and provider events, with controls where your role and inverter support them. |
| **Octopus** | Review connection health, next poll and Happy Hour credits. Where the server permits editing, manage the account and key, or change **Auto-booking**, **Live inverter control**, test event visibility and polling interval. |

[Site tabs](../frontend/src/components/SiteDashboard.tsx), [Now](../frontend/src/components/SiteNow.tsx),
[energy flow](../frontend/src/components/EnergyFlow.tsx), [History](../frontend/src/components/SiteDetail.tsx),
[time control](../frontend/src/components/TimeRangeControl.tsx), [device inventory](../frontend/src/components/DeviceTable.tsx),
[Octopus setup](../frontend/src/components/OctopusIntegration.tsx).

## Automation and scheduler

Automation combines recurring inverter groups and dated provider events on a timeline and in a
paginated list. Open an Octopus event to see **Booking details**. A booking can be awaiting
confirmation or carry a provider refusal. A booked event and an applied inverter group describe
separate operations. Configured Axle events appear alongside these items for visibility. Axle
events have no dashboard editing controls. Administrators can open **Diagnostics** for planned
actions and money-breaker details. [Automation view](../frontend/src/components/AutomationView.tsx),
[Octopus panel](../frontend/src/components/OctopusEventsPanel.tsx),
[Axle panel](../frontend/src/components/AxleEventsPanel.tsx).

For a controllable site, use **Mode scheduler** to enable or disable scheduling. Choose **Add group**
or select an existing group to open the editor. Set its start and end, work mode and applicable
power and state-of-charge fields. Use **Save** or confirm **Delete group**. The editor warns when a
save will remove the inverter's default all-day entry. Validation, overlap and ambiguous group
matches can cause the server to refuse a change. Administrators see detailed errors. Site owners
see validation detail recognised by the editor and a generic message for other failures.
Manual edits can reach the inverter while automated writes are in dry run.
[Scheduler editor](../frontend/src/components/SiteDashboard.tsx),
[manual handlers](../backend/src/adapters/rest_api.rs), [FoxESS group handling](../backend/src/adapters/foxess.rs).

When the paid-import limit is exceeded for an owned automated group, the breaker persists
the trip, attempts receipt-bound cleanup and blocks new automated schedule writes. The
**Money protection** tile displays **Tripped** and the trip time when available. Administrators
can confirm the reason in **Diagnostics**. An administrator with write access can select
**Reset breaker** in Automation after resolving the cause. A scoped
site owner or administrator can also use the reset API. Reset re-arms the breaker for future
eligible events and preserves terminal cleanup decisions.
[Money protection tile](../frontend/src/components/AutomationStatus.tsx),
[breaker state](../backend/src/app/mod.rs), [reset API](../backend/src/adapters/rest_api.rs),
[scheduler troubleshooting](troubleshooting.md#scheduling).

## Reports and alerts

In **Reports**, choose a site and a preset or custom date range. Open a statistic for more detail
or select **Export CSV**. Cost performance displays the available tariff comparison, savings,
solar and battery contribution and Happy Hours value. The panel shows meter coverage and
recorded half-hours where relevant. Monetary estimates require a connected tariff and pricing
for recorded slots. The **AI narrative** is optional. With no narrator configured, or if
narration fails, the recorded figures and alert summary are still shown.
[Reports](../frontend/src/pages/ReportsPage.tsx), [cost performance](../frontend/src/components/CostPerformance.tsx),
[report API](../backend/src/adapters/rest_api.rs).

In **Alerts**, filter recorded alerts by visible site, severity, active state and date. Use
**More filters** on mobile and page through the results. Reports include alert counts for their
selected period. [Alerts page](../frontend/src/pages/AlertsPage.tsx),
[alert queries](../backend/src/adapters/rest_api.rs).

## Admin, roles and sign-in

| Role | Dashboard access |
| --- | --- |
| Admin | Reads all sites, uses supported site controls, resets the breaker and opens Admin. |
| Site owner | Reads assigned sites and can make supported manual scheduler and Octopus integration changes for those sites. |
| Read-only | Reads telemetry, history, alerts, reports and permitted integration summaries for the assigned scope. |

**Admin** contains **Plants**, **Device models**, **Inverter sources**, **Alert options**,
**FoxESS Cloud + Axle VPP**, **Users & access** and **Sign-ins**. Use Sign-ins to inspect recorded
Access activity and last-seen information when audit storage is available. See the operator
guide for access setup and editing. [Admin sections](../frontend/src/admin/AdminPage.tsx),
[admin API](../backend/src/adapters/admin.rs), [operations](operations.md).

| Connection | Role and scope |
| --- | --- |
| Open mode | All connections have admin and fleet-wide scope. Demo mode separately blocks API mutations. |
| `admin_network` in network mode | A direct TCP peer in an admin CIDR gets fleet-wide admin. |
| `other` in network mode | Other direct peers get fleet-wide read-only access. |
| `loopback` in network mode with proxy trust off | Read-only access to the fleet. |
| `loopback` in network mode with proxy trust on | A recognised Cloudflare Access identity gets its configured role and scope. A request without a recognised identity gets read-only access with zero sites. Admin access in network mode comes from the admin CIDRs. |

Check `GET /api/me` from the same connection to see its role, ingress and sites. `["*"]` means
fleet-wide and `[]` means zero sites. [Authorization](../backend/src/adapters/auth.rs),
[request identity](../backend/src/adapters/ws_api.rs).

On an Access-protected connection, sign in using the emailed code when prompted. **Sign in**
keeps the current dashboard route for re-entry, and **Sign out** in the user menu ends the
Access session. The dashboard rechecks session status after reconnecting and when returning
after more than a minute away. An offline screen prompts you to reconnect.
[Session handling](../frontend/src/session.ts), [user menu](../frontend/src/App.tsx).

## Mobile, data freshness and app updates

Swipe horizontally across site content on a touch screen at mobile width to switch to an
adjacent tab. Use the tab bar for direct selection. Gestures are suppressed over inputs and charts
and while a sheet or other overlay is open. [Swipe handling](../frontend/src/useSwipeTabs.ts).

**Live** and **Reconnecting** describe the WebSocket connection. The age beside them describes
the newest snapshot in the current scope or site. The age turns stale after 150 seconds.
A live connection can still show stale data. Check the selected device's status for a poll
failure. MQTT devices omit expired measurements and show as offline when all fields are stale.
[Header](../frontend/src/App.tsx), [snapshot age](../frontend/src/snapshotAge.ts),
[MQTT staleness setting](configuration.md#source-tables-and-model-maps).

Use your browser's install or Add to Home Screen menu in a secure context to install the
production dashboard as a web app. When the app shows **New version available**, choose **Reload** to
activate the waiting update. Live readings require a connection to the dashboard.
[PWA build](../frontend/vite.config.ts), [registration](../frontend/src/pwa.ts),
[update prompt](../frontend/src/pwaUpdate.tsx).
