import { useState } from "react";
import dayjs from "dayjs";
import { DatePickerInput } from "@mantine/dates";
import { Button, SegmentedControl, Select } from "@mantine/core";
import { alertEmptyMessage, alertRangeMs, type AlertDateRange } from "../alerts";
import { api, type AlertSeverity, type Alert as AlertRecord } from "../api";
import { useAsync } from "../hooks";
import { routeScope } from "../route";
import { Sheet } from "../components/ui/Sheet";
import { TextPages } from "../components/ui/TextPages";
import { Pager, usePagedList } from "../components/ui/Pager";
import Loaded from "../components/Loaded";
import { useStore } from "../store";

const severityOptions: Array<{ value: AlertSeverity; label: string }> = [
  { value: "info", label: "Info" },
  { value: "warning", label: "Warning" },
  { value: "fault", label: "Fault" },
];

export default function AlertsPage() {
  const topology = useStore((s) => s.sites);
  const me = useStore((s) => s.me);
  const [site, setSite] = useState<string | null>(null);
  const [severity, setSeverity] = useState<AlertSeverity | null>(null);
  const [stateFilter, setStateFilter] = useState("all");
  const [range, setRange] = useState<AlertDateRange>(() => [
    dayjs().subtract(24, "hour").toDate(),
    new Date(),
  ]);
  const selectedRange = alertRangeMs(range);
  const plants = useAsync(() => api.plants(), []);
  const alerts = useAsync(
    () => selectedRange
      ? api.alerts({
        site: site ?? undefined,
        severity: severity ?? undefined,
        active: stateFilter === "active" ? true : undefined,
        from_ms: selectedRange.from,
        to_ms: selectedRange.to,
      })
      : Promise.resolve({ status: "ready" as const, alerts: [] }),
    [site, severity, stateFilter, selectedRange?.from, selectedRange?.to],
    JSON.stringify([site, severity, stateFilter, selectedRange?.from, selectedRange?.to]),
  );

  const [moreFilters, setMoreFilters] = useState(false);
  const [selected, setSelected] = useState<AlertRecord | null>(null);
  const scope = me ? routeScope(me, topology) : null;
  const scopedPlants = (plants.data ?? []).filter((plant) => scope?.sites.includes(plant.id));
  const visible = alerts.data?.status === "ready" ? alerts.data.alerts.filter((alert) => scope?.sites.includes(alert.plant)) : [];
  const paged = usePagedList(visible, 52, 56, JSON.stringify([site, severity, stateFilter, range]));
  const extraFilters = <>
    <SegmentedControl aria-label="Alert state" value={stateFilter} onChange={setStateFilter} data={[{ label: "All", value: "all" }, { label: "Active", value: "active" }]} />
    <DatePickerInput type="range" label="Alert date range" placeholder="Choose start and end dates" value={range}
      maxDate={new Date()} valueFormat="D MMM YYYY" onChange={setRange} />
  </>;
  return <div className="fitted-page alerts-page">
    <h1 className="page-title">Alerts</h1>
    <div className="fixed-toolbar alert-filters">
      <Select clearable label="Site" placeholder="All sites" data={scopedPlants.map((plant) => ({ value: plant.id, label: plant.name }))}
        value={site} onChange={setSite} disabled={plants.loading} error={plants.error ? "Could not load sites" : undefined} />
      <Select clearable label="Severity" placeholder="All severities" data={severityOptions} value={severity} onChange={(v) => setSeverity(v as AlertSeverity | null)} />
      <div className="desktop-filters">{extraFilters}</div>
      <Button className="mobile-filters" variant="default" onClick={() => setMoreFilters(true)}>More filters</Button>
    </div>
    <div className="paged-region" ref={paged.ref}>
      {!selectedRange ? <p className="muted">Choose both dates to view alert transitions.</p> :
        <Loaded state={alerts} role={me?.role} errorMessage="Alerts are temporarily unavailable.">
          {(result) => result.status === "not_configured" ? <p className="muted">Alert history is unavailable. The history store is not enabled for this server.</p>
            : !visible.length ? <p className="muted">No alerts recorded. {alertEmptyMessage(range)}</p>
            : <ul className="alert-list" aria-label="Alerts">{paged.items.map((alert) => <li key={alert.id}>
              <button type="button" className="alert-row" onClick={() => setSelected(alert)}>
                <span className="status-dot" data-status={alert.severity === "fault" ? "fault" : alert.severity === "warning" ? "attention" : "idle"} aria-label={alert.severity} />
                <span className="truncate">{alert.message}</span><span className="muted truncate">{scopedPlants.find((p) => p.id === alert.plant)?.name ?? alert.plant}</span>
                <span className="alert-state" data-status={alert.active ? "fault" : "idle"}>{alert.active ? "Active" : "Cleared"}</span>
              </button></li>)}</ul>}
        </Loaded>}
      <Pager total={paged.total} page={paged.page} pageSize={paged.pageSize} onChange={paged.setPage} />
    </div>
    <Sheet opened={moreFilters} onClose={() => setMoreFilters(false)} title="Alert filters"><div className="sheet-filters">{extraFilters}</div></Sheet>
    <Sheet opened={!!selected} onClose={() => setSelected(null)} title="Alert details">
      {selected && <><dl className="detail-fields">{Object.entries({ Severity: selected.severity, Site: selected.plant, Device: selected.device_sn || "—", Code: selected.code,
        Recorded: new Date(selected.recorded_at * 1000).toLocaleString(), State: selected.active ? "Active" : "Cleared" }).map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value}</dd></div>)}</dl>
        <TextPages key={selected.id} text={selected.message} /></>}
    </Sheet>
  </div>;
}
