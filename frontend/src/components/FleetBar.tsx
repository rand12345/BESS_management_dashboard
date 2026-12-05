import { useStore } from "../store";
import { snapshotAgeLabel, useSnapshotClock } from "../snapshotAge";
import { fleetReading } from "../fleet";
import type { Site } from "../types";

export default function FleetBar({ sites }: { sites: Site[] }) {
  const latest = useStore((s) => s.latest);
  const now = useSnapshotClock();
  const readings = sites.map((site) => fleetReading(site, latest, now));
  const sum = (field: "solar" | "battery" | "online" | "total") => readings.reduce((n, r) => n + (r[field] ?? 0), 0);
  const socs = readings.flatMap((r) => r.socs);
  // Oldest source is the fleet freshness bound; one fresh site cannot mask another.
  const snapshots = readings.flatMap((r) => r.snapshots);
  const oldest = snapshots.some((s) => !s) ? undefined : snapshots.reduce((a, b) => !a || (b && b.ts < a.ts) ? b : a, snapshots[0]);
  return <div className="fleet-totals" aria-label="Fleet totals">
    <span><small>Solar</small><strong data-status="generation">{sum("solar").toFixed(1)} kW</strong></span>
    <span><small>Battery power</small><strong>{sum("battery").toFixed(1)} kW</strong></span>
    <span><small>Fleet SoC</small><strong>{socs.length ? `${(socs.reduce((a, b) => a + b, 0) / socs.length).toFixed(0)}%` : "—"}</strong></span>
    <span><small>Online</small><strong>{sum("online")}/{sum("total")}</strong></span>
    <span><small>Data age</small><strong>{snapshotAgeLabel(oldest, now)}</strong></span>
  </div>;
}
