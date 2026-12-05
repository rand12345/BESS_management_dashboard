import { IconArrowUp, IconArrowDown } from "@tabler/icons-react";
import { useState } from "react";
import { useMediaQuery } from "@mantine/hooks";
import type { Site } from "../types";
import { useStore } from "../store";
import { compareFleetRows, FLEET_SORT_KEYS, fleetInverterPower, fleetPower, fleetReading, type FleetSortKey } from "../fleet";
import { useSnapshotClock } from "../snapshotAge";
import FleetBar from "../components/FleetBar";
import SiteCard, { SocBar } from "../components/SiteCard";
import { Pager, usePagedList } from "../components/ui/Pager";

export default function DashboardPage({ sites, onSelect }: { sites: Site[]; onSelect: (site: string) => void }) {
  const latest = useStore((s) => s.latest);
  const now = useSnapshotClock();
  const [sort, setSort] = useState<FleetSortKey>("name");
  const [direction, setDirection] = useState(1);
  const rows = sites.map((site) => fleetReading(site, latest, now)).sort((a, b) => direction * compareFleetRows(a, b, sort));
  const mobile = useMediaQuery("(max-width: 47.99em)");
  const paged = usePagedList(rows, 64, mobile ? 56 : 100, `${sort}/${direction}`, 44);
  return <div className="fitted-page fleet-page" data-compact={paged.rowHeight === 44}>
    <h1 className="page-title">Fleet</h1>
    {sites.length ? <><FleetBar sites={sites} />
      <div className="paged-region" ref={paged.ref}>
        <div className="fleet-mobile">{paged.items.map((r) => <SiteCard key={r.site.id} reading={r} onClick={() => onSelect(r.site.id)} />)}</div>
        <table className="fit-table fleet-desktop"><thead><tr>
          {FLEET_SORT_KEYS.map((key) => <th key={key} aria-sort={sort === key ? direction === 1 ? "ascending" : "descending" : "none"}>
            <button type="button" onClick={() => { setSort(key); setDirection(sort === key ? -direction : 1); }}>
              {key === "name" ? "Site" : key === "soc" ? "Battery SoC" : key === "solar" ? "Solar" : key === "inverter" ? "Inverter" : "Grid"}{sort === key && (direction === 1 ? <IconArrowUp size={16} aria-hidden="true" /> : <IconArrowDown size={16} aria-hidden="true" />)}
            </button></th>)}
        </tr></thead><tbody>{paged.items.map((r) => <tr key={r.site.id} tabIndex={0} role="button" aria-label={`Open ${r.site.name}`}
          onClick={() => onSelect(r.site.id)} onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onSelect(r.site.id); } }}>
          <td><span className="status-dot" data-status={r.status === "online" ? "generation" : r.status === "fault" ? "fault" : "attention"} aria-label={r.status} /> {r.site.name}</td>
          <td data-status="generation">{fleetPower(r.solar)}</td>
          <td title="Inverter drawing power, e.g. charging the battery from the grid">{fleetInverterPower(r.inverter)}</td>
          <td data-status={r.grid == null || Math.abs(r.grid) < 0.05 ? "idle" : r.grid < 0 ? "export" : "import"}>{r.grid == null ? "" : r.grid <= -0.05 ? "Export " : r.grid >= 0.05 ? "Import " : ""}{fleetPower(r.grid)}</td>
          <td><SocBar value={r.soc} /></td>
        </tr>)}</tbody></table>
        <Pager total={paged.total} page={paged.page} pageSize={paged.pageSize} onChange={paged.setPage} />
      </div></> : <p className="muted">No sites available.</p>}
  </div>;
}
