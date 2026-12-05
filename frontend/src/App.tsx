import { lazy, Suspense, useEffect, useMemo, useState } from "react";
import { Alert, Center, Loader, Menu, Select, Text, Tooltip, useComputedColorScheme, useMantineColorScheme } from "@mantine/core";
import { IconBell, IconBuildingCommunity, IconClock, IconDevices, IconPlug, IconFileReport,
  IconSettings, IconLayoutGrid, IconLogout, IconMoon, IconSettingsAutomation, IconSun, IconUser, IconWifi, IconWifiOff } from "@tabler/icons-react";
import { api, type Instance } from "./api";
import { connectWs, useStore } from "./store";
import { checkSession, isAccess, signIn, startSession, useSession } from "./session";
import { PwaUpdatePrompt } from "./pwaUpdate";
import ErrorBoundary from "./components/ErrorBoundary";
import DashboardPage from "./pages/DashboardPage";
import { formatRoute, routeScope, SITE_TABS, useRoute, type Route } from "./route";
import { snapshotAgeLabel, snapshotIsStale, useSnapshotClock } from "./snapshotAge";
const SiteDashboard = lazy(() => import("./components/SiteDashboard"));
const AlertsPage = lazy(() => import("./pages/AlertsPage"));
const AdminPage = lazy(() => import("./admin/AdminPage"));
const ReportsPage = lazy(() => import("./pages/ReportsPage"));

const tabItems = [
  { id: "now", label: "Now", icon: IconSun },
  { id: "automation", label: "Automation", icon: IconSettingsAutomation },
  { id: "history", label: "History", icon: IconClock },
  { id: "devices", label: "Devices", icon: IconDevices },
  { id: "octopus", label: "Octopus", icon: IconPlug },
] as const;

export default function App() {
  const sessionState = useSession((s) => s.state);
  const connected = useStore((s) => s.connected);
  const me = useStore((s) => s.me);
  const session = import.meta.env.SSR && me ? "ready" : sessionState;
  const sites = useStore((s) => s.sites);
  const topologyReady = useStore((s) => s.topologyReady);
  const latest = useStore((s) => s.latest);
  const scope = useMemo(() => me && (import.meta.env.SSR || topologyReady)
    ? routeScope(me, sites) : null, [me, sites, topologyReady]);
  const visibleSites = sites.filter((site) => scope?.sites.includes(site.id));
  const [route, navigate] = useRoute(scope);
  const [lastSite, setLastSite] = useState<string>();
  const [instance, setInstance] = useState<Instance>();
  const { toggleColorScheme } = useMantineColorScheme();
  const colorScheme = useComputedColorScheme("dark");
  const now = useSnapshotClock();
  const newest = Object.values(latest).filter((snap) => scope?.sites.includes(snap.site)
    && (route?.view !== "site" || snap.site === route.site)).sort((a, b) => b.ts - a.ts)[0];
  const stale = snapshotIsStale(newest, now);
  const role = me?.role === "admin" ? "Admin" : me?.role === "site_owner" ? "Site owner" : "Read-only";
  const identity = me?.email ?? (instance?.auth_mode === "open" ? "Open access"
    : me?.role === "admin" ? "Trusted network" : "Guest");
  // The existing API calls Cloudflare's authenticated proxy ingress "loopback".
  const canSignOut = isAccess(me);

  useEffect(startSession, []);
  useEffect(() => {
    if (session !== "ready") return;
    let active = true;
    void api.instance().then((status) => { if (active) setInstance(status); }).catch(() => {});
    return () => { active = false; };
  }, [session]);
  useEffect(() => { if (session === "ready") return connectWs(canSignOut ? checkSession : undefined); }, [session, canSignOut]);
  useEffect(() => { if (route?.view === "site") setLastSite(route.site); }, [route]);
  // Match the browser chrome to an explicit in-app scheme change as well as OS preference.
  useEffect(() => {
    for (const meta of document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]')) {
      meta.content = colorScheme === "dark" ? "#131a20" : "#eff3f7";
    }
  }, [colorScheme]);

  const siteId = route?.view === "site" ? route.site : scope?.sites.includes(lastSite ?? "") ? lastSite : visibleSites[0]?.id;
  const sections = [
    ...(scope?.fleet ? [{ label: "Fleet", icon: IconLayoutGrid, route: { view: "fleet" } as Route }] : []),
    ...(siteId ? [{ label: "Site", icon: IconBuildingCommunity, route: { view: "site", site: siteId, tab: "now" } as Route }] : []),
    { label: "Alerts", icon: IconBell, route: { view: "alerts" } as Route },
    { label: "Reports", icon: IconFileReport, route: { view: "reports" } as Route },
    ...(me?.role === "admin" ? [{ label: "Admin", icon: IconSettings, route: { view: "admin", section: "plants" } as Route }] : []),
  ];
  const tabs = route?.view === "site" ? tabItems.map((tab) => ({ label: tab.label, icon: tab.icon,
    route: { view: "site", site: route.site, tab: tab.id } as Route })) : [];
  const active = (target: Route) => route?.view === target.view && (target.view !== "site"
    || (route.view === "site" && target.site === route.site && target.tab === route.tab));
  const navLink = (item: typeof sections[number], iconOnly = false) => <a key={item.label}
    className="nav-button" href={formatRoute(item.route, window.location.search)} aria-label={item.label}
    aria-current={(iconOnly ? route?.view === item.route.view : active(item.route)) ? "page" : undefined}
    onClick={(event) => {
      if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      event.preventDefault(); navigate(item.route);
    }}><item.icon size={21} aria-hidden="true" />{!iconOnly && item.label}</a>;
  const mobileItems = tabs.length ? tabs
    : sections.filter((s) => s.label !== "Site" || !scope?.fleet);

  if (session !== "ready") return <main className="session-screen" aria-live="polite">
    <h1>{session === "signed-out" ? "Sign in" : session === "offline" ? "Offline"
      : session === "no-access" ? new URLSearchParams(window.location.search).get("view") === "admin" ? "Not found" : `No access for ${me?.email}`
      : session === "checking" ? "Connecting to your dashboard…" : "Connection unavailable"}</h1>
    {session === "signed-out" && <><p>Sign in with your emailed code to return to this page.</p><button className="session-primary" onClick={signIn}>Sign in</button></>}
    {session === "no-access" && <a href="/cdn-cgi/access/logout">Sign out</a>}
    {session === "offline" && <><span className="data-age">Offline</span><p>Live readings are unavailable. Reconnect to continue.</p></>}
    {session === "unavailable" && <button className="session-primary" onClick={() => { void checkSession(); }}>Try again</button>}
    <PwaUpdatePrompt />
  </main>;

  return <div className="app-shell">
    <PwaUpdatePrompt />
    <nav className="app-rail" aria-label="Sections">
      {scope && sections.map((item) => <Tooltip key={item.label} label={item.label} position="right">
        {navLink(item, true)}
      </Tooltip>)}
    </nav>
    <header className="app-header">
      <span className="app-brand">BESS Dashboard</span>
      <Select className="site-switcher" aria-label="Site" allowDeselect={false}
        value={route?.view === "site" ? route.site : null}
        placeholder={route?.view === "fleet" ? "Fleet" : route?.view === "alerts" ? "Alerts" : route?.view === "reports" ? "Reports" : "Choose site"}
        data={visibleSites.map((site) => ({ value: site.id, label: site.name }))}
        onChange={(site) => { if (site) navigate({ view: "site", site, tab: "now" }); }}
        styles={{ input: { fontSize: 16 } }} />
      <span className="data-age" data-stale={stale || undefined}>{snapshotAgeLabel(newest, now)}</span>
      <span className="connection" data-live={connected} role="status" aria-label={connected ? "Live" : "Reconnecting"}>
        {connected ? <IconWifi size={18} aria-hidden="true" /> : <IconWifiOff size={18} aria-hidden="true" />}
        <span className="connection-label">{connected ? "Live" : "Reconnecting…"}</span>
      </span>
      <Menu position="bottom-end" withinPortal>
        <Menu.Target><button type="button" className="user-button" aria-label="User menu"><IconUser size={22} aria-hidden="true" /></button></Menu.Target>
        <Menu.Dropdown>
          <Menu.Label>{identity}</Menu.Label><Menu.Label>{role}</Menu.Label>
          <Menu.Item leftSection={colorScheme === "dark" ? <IconSun size={18} aria-hidden="true" /> : <IconMoon size={18} aria-hidden="true" />}
            onClick={toggleColorScheme}>Use {colorScheme === "dark" ? "light" : "dark"} theme</Menu.Item>
          {scope && sections.map((item) => <Menu.Item key={item.label} component="a"
            href={formatRoute(item.route, window.location.search)} aria-current={route?.view === item.route.view ? "page" : undefined}
            leftSection={<item.icon size={18} aria-hidden="true" />} onClick={(event) => {
              if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
              event.preventDefault(); navigate(item.route);
            }}>{item.label}</Menu.Item>)}
          {canSignOut && <Menu.Item component="a" href="/cdn-cgi/access/logout" leftSection={<IconLogout size={18} aria-hidden="true" />}>Sign out</Menu.Item>}
        </Menu.Dropdown>
      </Menu>
    </header>
    <nav className="site-tabs" aria-label="Site tabs">{tabs.map((item) => navLink(item))}</nav>
    <main className="app-main" aria-label="Content">
      {instance?.demo && <Alert color="blue" mb="sm">Demo mode — run <code>bess-dashboard init</code></Alert>}
      {instance?.open_access_warning && me?.role === "admin" &&
        <Alert color="orange" mb="sm">Open access — anyone who can reach this server can control it</Alert>}
      <div className="app-content"><ErrorBoundary key={route?.view === "site" ? `${route.site}/${route.tab}` : route?.view}>
        <Suspense fallback={<Center mih={180}><Loader /></Center>}>
          {!route ? <Center mih={180}><Text c="dimmed">Connecting to your dashboard…</Text></Center>
            : route.view === "fleet" ? <DashboardPage sites={visibleSites} onSelect={(site) => navigate({ view: "site", site, tab: "now" })} />
            : route.view === "site" ? <SiteDashboard key={route.site} siteId={route.site} tab={route.tab} tabs={tabs.flatMap((item) => item.route.view === "site" ? [item.route.tab] : [])} onTab={(tab) => navigate({ view: "site", site: route.site, tab })} />
            : route.view === "admin" && me?.role === "admin" ? <AdminPage key={route.section} route={route} navigate={navigate} authMode={instance?.auth_mode} />
            : route.view === "not-found" ? <Center mih={180}><Text>Not found</Text></Center>
            : route.view === "alerts" ? <AlertsPage /> : <ReportsPage />}
        </Suspense>
      </ErrorBoundary></div>
    </main>
    <nav className="app-bottom" aria-label={tabs.length ? `Site tabs: ${SITE_TABS.join(", ")}` : "Sections"}>
      {scope && mobileItems.map((item) => navLink(item))}
    </nav>
  </div>;
}
