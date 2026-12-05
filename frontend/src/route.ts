import { useCallback, useEffect, useState } from "react";
import type { Me } from "./api";

export const SITE_TABS = ["now", "automation", "history", "devices", "octopus"] as const;
export type SiteTab = typeof SITE_TABS[number];
export const ADMIN_SECTIONS = ["plants", "models", "sources", "alerts", "vpp", "users", "signins"] as const;
export type AdminSection = typeof ADMIN_SECTIONS[number];
export type AdminRoute = { view: "admin"; section: AdminSection; site?: string; inverter?: string };
export type Route = AdminRoute | { view: "not-found" } | { view: "fleet" | "alerts" | "reports" } | { view: "site"; site: string; tab: SiteTab };
export type RouteScope = { sites: readonly string[]; fleet: boolean; admin?: boolean };

export function routeScope(me: Me, topology: readonly { id: string }[]): RouteScope {
  const all = me.role === "admin" || me.sites.includes("*");
  const sites = all ? topology.map((site) => site.id) : [...new Set(me.sites)];
  return { sites, fleet: sites.length !== 1, admin: me.role === "admin" };
}

export function landingRoute(scope: RouteScope): Route {
  return !scope.fleet && scope.sites.length === 1
    ? { view: "site", site: scope.sites[0], tab: "now" }
    : { view: "fleet" };
}

export function parseRoute(search: string, scope: RouteScope): Route {
  const params = new URLSearchParams(search.startsWith("/?") ? search.slice(1) : search);
  if (params.get("view") === "admin") {
    if (!scope.admin) return { view: "not-found" };
    const section = params.get("section");
    const route: AdminRoute = { view: "admin", section: ADMIN_SECTIONS.includes(section as AdminSection) ? section as AdminSection : "plants" };
    const site = params.get("site"), inverter = params.get("inverter");
    if (site && ["plants", "alerts", "vpp"].includes(route.section)) route.site = site;
    if (inverter && route.section === "sources") route.inverter = inverter;
    return route;
  }
  if (params.get("view") === "not-found") return { view: "not-found" };
  const site = params.get("site");
  if (site) {
    if (!scope.sites.includes(site)) return params.get("tab") === "octopus" ? { view: "not-found" } : landingRoute(scope);
    const tab = params.get("tab");
    return { view: "site", site, tab: SITE_TABS.includes(tab as SiteTab) ? tab as SiteTab : "now" };
  }
  const view = params.get("view");
  if (view === "alerts" || view === "reports") return { view };
  return landingRoute(scope);
}

/** Routing owns the view, item and tab keys. Range and other query parameters survive. */
export function formatRoute(route: Route, search = ""): string {
  const params = new URLSearchParams(search);
  for (const key of ["view", "site", "tab", "section", "inverter"]) params.delete(key);
  if (route.view === "site") {
    params.set("site", route.site);
    params.set("tab", route.tab);
  } else {
    params.set("view", route.view);
    if (route.view === "admin") {
      params.set("section", route.section);
      if (route.site) params.set("site", route.site);
      if (route.inverter) params.set("inverter", route.inverter);
    }
  }
  return `/?${params}`;
}

export function useRoute(scope: RouteScope | null) {
  const [search, setSearch] = useState(() => window.location.pathname === "/admin" ? "?view=admin" : window.location.search);
  useEffect(() => {
    const restore = () => setSearch(window.location.pathname === "/admin" ? "?view=admin" : window.location.search);
    window.addEventListener("popstate", restore);
    return () => window.removeEventListener("popstate", restore);
  }, []);
  const route = scope ? parseRoute(search, scope) : null;
  const canonical = route ? formatRoute(route, search) : null;
  useEffect(() => {
    if (route) {
      const href = formatRoute(route, window.location.search);
      if (`${window.location.pathname}${window.location.search}` !== href) {
        window.history.replaceState(window.history.state, "", href);
      }
    }
    // The canonical URL is the stable dependency. Read current query parameters to keep independent range changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [canonical]);
  const navigate = useCallback((next: Route) => {
    if (!scope) return;
    const safe = parseRoute(formatRoute(next), scope);
    const href = formatRoute(safe, window.location.search);
    if (`${window.location.pathname}${window.location.search}` !== href) {
      window.history.pushState(null, "", href);
    }
    setSearch(window.location.search);
  }, [scope]);
  return [route, navigate] as const;
}
