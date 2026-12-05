import { useCallback, useEffect, useMemo, useState } from "react";
import { Button, Select, TextInput } from "@mantine/core";
import type { Device } from "../api";
import { key, useStore } from "../store";
import { snapshotAgeLabel, snapshotIsStale, useSnapshotClock } from "../snapshotAge";
import { Pager, usePagedList } from "./ui/Pager";
import { Sheet } from "./ui/Sheet";

/// Live-store key for a device: a battery is `site/parentInverter/battery`,
/// anything else `site/id`. Lets the table overlay live SoC / online state.
function liveKey(d: Device): string {
  if (d.category === "Battery" && d.parent_inverter)
    return key(d.plant, d.parent_inverter, d.id);
  return key(d.plant, d.id);
}

type Col = {
  id: string;
  label: string;
  filter: "text" | "select";
  text: (d: Device, soc: number | null, online: boolean) => string; // display + filter value
  num?: (d: Device, soc: number | null) => number; // numeric sort override
};

const COLS: Col[] = [
  { id: "name", label: "Device", filter: "text", text: (d) => d.name },
  { id: "category", label: "Category", filter: "select", text: (d) => d.category },
  { id: "parent", label: "Parent Inverter", filter: "select", text: (d) => d.parent_inverter ?? "—" },
  { id: "site", label: "Site", filter: "select", text: (d) => (d.assigned ? d.plant : "Orphaned") },
  { id: "sn", label: "Serial", filter: "text", text: (d) => d.sn },
  {
    id: "soc",
    label: "SoC",
    filter: "text",
    text: (_d, soc) => (soc == null ? "—" : `${soc.toFixed(0)}%`),
    num: (_d, soc) => (soc == null ? -1 : soc),
  },
  { id: "status", label: "Status", filter: "select", text: (_d, _soc, online) => (online ? "Online" : "—") },
];

export default function DeviceTable({ devices }: { devices: Device[] }) {
  const latest = useStore((s) => s.latest);
  const now = useSnapshotClock();
  const [sortKey, setSortKey] = useState("name");
  const [sortDir, setSortDir] = useState<1 | -1>(1);
  const [filters, setFilters] = useState<Record<string, string>>({});
  const setFilter = useCallback((id: string, v: string | null) => setFilters((f) => ({ ...f, [id]: v ?? "" })), []);
  const [filterSheet, setFilterSheet] = useState(false);
  const [selected, setSelected] = useState<Device | null>(null);
  const selectOptions = useMemo<Record<string, string[]>>(
    () => Object.fromEntries(
      COLS.filter((c) => c.filter === "select").map((c) => [
        c.id,
        [...new Set(devices.map((d) => {
          const snap = latest[liveKey(d)];
          const soc = snap?.telemetry?.battery_soc_pct ?? d.soc_pct;
          const online = snap?.online === true;
          return c.text(d, soc, online);
        }))].sort((a, b) => a.localeCompare(b)),
      ]),
    ),
    [devices, latest],
  );

  useEffect(() => {
    COLS.filter((c) => c.filter === "select").forEach((c) => {
      const selected = filters[c.id];
      if (selected && !selectOptions[c.id].includes(selected)) setFilter(c.id, "");
    });
  }, [filters, selectOptions, setFilter]);

  const rows = useMemo(() => {
    // Pair each device with its live SoC overlay.
    const withSoc = devices.map((d) => {
      const snap = latest[liveKey(d)];
      const soc = snap?.telemetry?.battery_soc_pct ?? d.soc_pct;
      const online = snap?.online === true;
      const stale = snapshotIsStale(snap, now);
      const age = snapshotAgeLabel(snap, now);
      return { d, soc, online, stale, age };
    });
    // Text filters contain-match; selects match exactly.
    const filtered = withSoc.filter(({ d, soc, online }) =>
      COLS.every((c) => {
        const value = filters[c.id] ?? "";
        if (c.filter === "select") return !value || c.text(d, soc, online) === value;
        const q = value.trim().toLowerCase();
        return !q || c.text(d, soc, online).toLowerCase().includes(q);
      }),
    );
    // Sort by the active column (numeric if it provides `num`, else string).
    const col = COLS.find((c) => c.id === sortKey) ?? COLS[0];
    filtered.sort((a, b) => {
      if (col.num) return (col.num(a.d, a.soc) - col.num(b.d, b.soc)) * sortDir;
      return col.text(a.d, a.soc, a.online).localeCompare(col.text(b.d, b.soc, b.online)) * sortDir;
    });
    return filtered;
  }, [devices, latest, now, sortKey, sortDir, filters]);

  const paged = usePagedList(rows, 64, 100, JSON.stringify([sortKey, sortDir, filters]));
  const selectedRow = rows.find((row) => row.d.id === selected?.id);
  return <div className="fitted-page devices-page">
    <div className="fixed-toolbar"><h1 className="page-title">Devices</h1><span className="muted">{devices.length} total</span></div>
    <div className="fixed-toolbar">
      <Select aria-label="Sort devices by" value={sortKey} onChange={(v) => setSortKey(v ?? "name")} data={COLS.map((c) => ({ value: c.id, label: c.label }))} />
      <Button variant="default" aria-label="Reverse device sort" onClick={() => setSortDir((v) => v === 1 ? -1 : 1)}>{sortDir === 1 ? "Ascending" : "Descending"}</Button>
      <Button variant="default" onClick={() => setFilterSheet(true)}>Filters</Button>
    </div>
    <div className="paged-region" ref={paged.ref}>
      {rows.length ? <>
        <div className="device-mobile">{paged.items.map(({ d, online, stale }) => <button className="device-row" type="button" key={d.id} onClick={() => setSelected(d)}>
          <strong className="truncate">{d.name}</strong><span>{d.category}</span><span data-status={online && !stale ? "generation" : "attention"}>{online ? stale ? "Stale" : "Online" : d.communication}</span>
        </button>)}</div>
        <table className="fit-table device-desktop"><thead><tr>{COLS.map((c) => <th key={c.id}>{c.label}</th>)}</tr></thead>
          <tbody>{paged.items.map(({ d, soc, online, stale, age }) => <tr key={d.id} role="button" tabIndex={0} aria-label={`Device ${d.name}`}
            onClick={() => setSelected(d)} onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setSelected(d); } }}>
            {COLS.map((c) => <td className="truncate" key={c.id} title={c.text(d, soc, online)}>{c.id === "status" ? `${online ? stale ? "Stale" : "Online" : d.communication} · ${age}` : c.text(d, soc, online)}</td>)}
          </tr>)}</tbody></table>
      </> : <p className="muted">{devices.length ? "No devices match the filters." : "No devices for this site."}</p>}
      <Pager total={paged.total} page={paged.page} pageSize={paged.pageSize} onChange={paged.setPage} />
    </div>
    <Sheet opened={filterSheet} onClose={() => setFilterSheet(false)} title="Device filters">
      <div className="filter-grid">{COLS.map((c) => c.filter === "select"
        ? <Select key={c.id} clearable label={c.label} data={selectOptions[c.id]} value={filters[c.id] || null} onChange={(v) => setFilter(c.id, v)} />
        : <TextInput key={c.id} label={c.label} value={filters[c.id] ?? ""} onChange={(e) => setFilter(c.id, e.currentTarget.value)} />)}</div>
      <Button variant="default" onClick={() => setFilters({})}>Clear filters</Button>
    </Sheet>
    <Sheet opened={selected !== null} onClose={() => setSelected(null)} title="Device details">
      {selected && <dl className="detail-fields">{Object.entries({ Device: selected.name, ID: selected.id, Category: selected.category, Serial: selected.sn,
        Site: selected.assigned ? selected.plant : "Orphaned", "Parent inverter": selected.parent_inverter ?? "—", Communication: selected.communication,
        Grid: selected.grid ?? "—", Status: selected.status, SoC: selectedRow?.soc == null ? "—" : `${selectedRow.soc.toFixed(0)}%`, "Data age": selectedRow?.age ?? "—" })
        .map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value}</dd></div>)}</dl>}
    </Sheet>
  </div>;
}
