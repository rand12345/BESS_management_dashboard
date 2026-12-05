import type { Site, Snapshot } from "./types";
import { siteUnits } from "./store";
import { livePower } from "./siteNow";
import { activeFault } from "./components/InverterFaultBadge";
import { snapshotIsStale } from "./snapshotAge";

/** Sum source-backed units; missing readings stay unknown. */
export function fleetReading(site: Site, latest: Record<string, Snapshot>, now: number) {
  const units = siteUnits(site);
  const snapshots = units.map((unit) => latest[unit.key]);
  const powers = snapshots.filter((s): s is Snapshot => !!s).map((s) => livePower(s.telemetry));
  const inverterValues = snapshots.flatMap((s) => {
    const watts = s?.telemetry.inverter_power_w;
    return watts != null && Number.isFinite(watts) ? [watts / 1000] : [];
  });
  const sum = (field: "solar" | "grid" | "battery") => {
    const values = powers.flatMap((p) => p[field] == null ? [] : [p[field]!]);
    return values.length ? values.reduce((a, b) => a + b, 0) : undefined;
  };
  const socs = powers.flatMap((p) => p.soc == null ? [] : [p.soc]);
  const fault = snapshots.some((s) => s && (activeFault(s.telemetry) || (s.telemetry.extra?.alert_level ?? 0) >= 2 || !s.online));
  const stale = !snapshots.length || snapshots.some((s) => snapshotIsStale(s, now));
  return { site, solar: sum("solar"), grid: sum("grid"), battery: sum("battery"),
    inverter: inverterValues.length ? inverterValues.reduce((a, b) => a + b, 0) : undefined,
    soc: socs.length ? socs.reduce((a, b) => a + b, 0) / socs.length : undefined,
    socs, snapshots, total: units.length, online: snapshots.filter((s) => s?.online && !snapshotIsStale(s, now)).length,
    status: fault ? "fault" : stale ? "stale" : "online" };
}
export type FleetReading = ReturnType<typeof fleetReading>;
export const FLEET_SORT_KEYS = ["name", "solar", "inverter", "grid", "soc"] as const;
export type FleetSortKey = typeof FLEET_SORT_KEYS[number];

export function compareFleetRows(a: FleetReading, b: FleetReading, sort: FleetSortKey): number {
  if (sort === "name") return a.site.name.localeCompare(b.site.name);
  const left = a[sort] ?? -Infinity;
  const right = b[sort] ?? -Infinity;
  return left === right ? 0 : left - right;
}

export const fleetPower = (value: number | undefined) => value == null ? "—" : `${Math.abs(value).toFixed(1)} kW`;
export const fleetInverterPower = (value: number | undefined) => value == null ? "—" : `${value.toFixed(1)} kW`;
