import { create } from "zustand";
import { api, type Me } from "./api";
import {
  liveBufferCapacity,
  mergeLivePoints,
  type LivePoint,
} from "./history";
import type { ServerMsg, Site, Snapshot } from "./types";

export type Point = LivePoint;

interface State {
  me: Me | null;
  sites: Site[];
  latest: Record<string, Snapshot>; // key: `${site}/${inv}[/${battery}]`
  history: Record<string, Point[]>;
  historyCaps: Record<string, number>;
  connected: boolean;
  topologyReady: boolean;
}

export const useStore = create<State>(() => ({
  me: null,
  sites: [],
  latest: {},
  history: {},
  historyCaps: {},
  connected: false,
  topologyReady: false,
}));

let meRequest: Promise<void> | null = null;

export function fetchMe(): Promise<void> {
  // StrictMode and repeated callers share one retry loop.
  if (meRequest) return meRequest;
  meRequest = (async () => {
    const delays = [2_000, 5_000, 15_000, 60_000];
    for (let attempt = 0; ; attempt += 1) {
      try {
        useStore.setState({ me: await api.me() });
        return;
      } catch {
        useStore.setState({ me: null }); // fail safe until identity is known
        await new Promise((resolve) => setTimeout(resolve, delays[Math.min(attempt, delays.length - 1)]));
      }
    }
  })().finally(() => { meRequest = null; });
  return meRequest;
}

export function isAdmin(me: Me | null): boolean {
  return me?.role === "admin";
}

/** May this identity perform a site-scoped WRITE (scheduler/money-breaker) on siteId? */
export function canWriteSite(me: Me | null, siteId: string): boolean {
  if (!me) return false;
  if (me.role === "admin") return true;
  if (me.role === "site_owner") return me.sites.includes("*") || me.sites.includes(siteId);
  return false; // read_only never writes
}

/// Stable telemetry key. A battery reading is `site/inv/battery`; an inverter's
/// own reading is `site/inv`. Mirrors the backend task key.
export const key = (site: string, inv: string, batt?: string) =>
  batt ? `${site}/${inv}/${batt}` : `${site}/${inv}`;

const CLOUD_CADENCE_MS = 60_000;

/** Seed the visible live-chart buffer from persisted history before incoming
 * WebSocket samples extend it. Capacity is derived from window/cadence: 120
 * samples now means about two hours, not the old two minutes. */
export function seedLiveHistory(key: string, points: Point[], visibleWindowMs: number) {
  const capacity = liveBufferCapacity(visibleWindowMs, CLOUD_CADENCE_MS);
  useStore.setState((state) => ({
    history: {
      ...state.history,
      [key]: mergeLivePoints(points, state.history[key] ?? [], capacity),
    },
    historyCaps: { ...state.historyCaps, [key]: capacity },
  }));
}

/// A telemetry-producing unit within a site: a real sourced inverter or battery.
export type Unit = {
  key: string;
  id: string; // battery id, or inverter id
  name: string;
  manufacturer: string;
  model: string;
  kind: "inverter" | "battery";
  inverterId: string; // parent inverter (== id when kind === "inverter")
};

/// Enumerate a site's telemetry units (sourced inverters + all batteries).
export function siteUnits(site: Site): Unit[] {
  const out: Unit[] = [];
  for (const inv of site.inverters) {
    if (inv.has_source) {
      out.push({
        key: key(site.id, inv.id),
        id: inv.id,
        name: inv.name,
        manufacturer: inv.manufacturer,
        model: inv.model,
        kind: "inverter",
        inverterId: inv.id,
      });
    }
    for (const b of inv.batteries ?? []) {
      out.push({
        key: key(site.id, inv.id, b.id),
        id: b.id,
        name: b.name,
        manufacturer: b.manufacturer,
        model: b.model,
        kind: "battery",
        inverterId: inv.id,
      });
    }
  }
  return out;
}

/** Connect to the backend WS with auto-reconnect; feed the store. */
export function connectWs(checkSession?: () => Promise<boolean>) {
  let stopped = false;
  let socket: WebSocket | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  const url = `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/ws`;
  const open = () => {
    if (stopped) return;
    const ws = socket = new WebSocket(url);
    ws.onopen = () => { if (!stopped) useStore.setState({ connected: true }); };
    ws.onclose = async () => {
      if (stopped) return;
      useStore.setState({ connected: false });
      const allowed = checkSession ? await checkSession() : true;
      if (!stopped && allowed) retry = setTimeout(open, 1500);
    };
    ws.onmessage = (e) => {
      if (stopped) return;
      const m: ServerMsg = JSON.parse(e.data);
      if (m.type === "hello") {
        useStore.setState({ sites: m.sites, topologyReady: true });
        return;
      }
      const k = key(m.site, m.inverter, m.battery);
      const t = m.telemetry || {};
      const p: Point = {
        ts: m.ts,
        // Missing live fields remain gaps. A zero is only displayed when the
        // source explicitly supplied one.
        pv: t.pv_power_w === undefined ? null : t.pv_power_w / 1000,
        soc: t.battery_soc_pct ?? null,
        inv: t.inverter_power_w === undefined ? null : t.inverter_power_w / 1000,
      };
      useStore.setState((s) => ({
        latest: { ...s.latest, [k]: m },
        history: {
          ...s.history,
          [k]: mergeLivePoints(
            s.history[k] ?? [],
            [p],
            s.historyCaps[k] ?? liveBufferCapacity(2 * 60 * 60 * 1_000, CLOUD_CADENCE_MS),
          ),
        },
      }));
    };
  };
  open();
  return () => {
    stopped = true;
    clearTimeout(retry);
    if (socket) { socket.onclose = null; socket.close?.(); }
    useStore.setState({ connected: false, topologyReady: false });
  };
}
