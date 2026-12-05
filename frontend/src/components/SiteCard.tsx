import type { FleetReading } from "../fleet";
import { fleetInverterPower, fleetPower } from "../fleet";

export function SocBar({ value }: { value?: number }) {
  return <span className="soc-reading"><span>{value == null ? "—" : `${value.toFixed(0)}%`}</span>
    <span className="soc-track" aria-hidden="true"><span style={{ width: `${Math.max(0, Math.min(100, value ?? 0))}%` }} /></span></span>;
}

/** The mobile fleet destination is one dense, native button. */
export default function SiteCard({ reading: r, onClick }: { reading: FleetReading; onClick: () => void }) {
  return <button className="fleet-row" type="button" onClick={onClick} aria-label={`Open ${r.site.name}`}>
    <span className="fleet-site"><span className="status-dot" data-status={r.status === "online" ? "generation" : r.status === "fault" ? "fault" : "attention"} aria-label={r.status} />
      <span className="truncate">{r.site.name}</span></span>
    <span data-status="generation"><small>Solar</small>{fleetPower(r.solar)}</span>
    <span title="Inverter drawing power, e.g. charging the battery from the grid"><small>Inverter</small>{fleetInverterPower(r.inverter)}</span>
    <span data-status={r.grid == null || Math.abs(r.grid) < 0.05 ? "idle" : r.grid < 0 ? "export" : "import"}><small>{r.grid == null ? "Grid" : r.grid <= -0.05 ? "Export" : r.grid >= 0.05 ? "Import" : "Grid"}</small>{fleetPower(r.grid)}</span>
    <SocBar value={r.soc} />
  </button>;
}
