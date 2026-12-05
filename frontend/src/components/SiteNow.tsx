import { useMemo } from "react";
import type { ReactNode } from "react";
import type { FoxessSettings, HistoryResult, SiteEnergyToday } from "../api";
import type { Async } from "../hooks";
import type { LivePoint } from "../history";
import type { Snapshot } from "../types";
import { useStore } from "../store";
import { livePower, nowStatus } from "../siteNow";
import { nextActionLabel, nextAutomation } from "../automation";
import { useAutomationData } from "../useAutomationData";
import { useSnapshotClock } from "../snapshotAge";
import { Kpi } from "./ui/Kpi";
import { StatusLine } from "./ui/StatusLine";
import { TimeSeries } from "./ui/TimeSeries";
import { AutomationSourceNotice } from "./AutomationSourceNotice";
import EnergyFlow from "./EnergyFlow";

export default function SiteNow({ siteId, snap, points, history, timezone: energyTimezone, settings, energy, unitPicker, onTab }: {
  siteId: string; snap?: Snapshot; points: LivePoint[]; history: Async<HistoryResult>; timezone?: string;
  settings: FoxessSettings | null; energy?: Async<SiteEnergyToday>; unitPicker?: ReactNode;
  onTab?: (tab: "history" | "automation") => void;
}) {
  const me = useStore((s) => s.me);
  const now = useSnapshotClock(30000);
  const { octopus, axle } = useAutomationData(siteId);
  const timezone = octopus.data?.status === "ready" ? octopus.data.timezone : energyTimezone ?? "Europe/London";
  const next = useMemo(() => nextAutomation(settings, octopus.data, axle.data?.events ?? [], now, timezone), [settings, octopus.data, axle.data, now, timezone]);
  const liveControl = octopus.data?.status !== "ready" || (!octopus.data.dry_run && !(octopus.data.money_breaker.armed && octopus.data.money_breaker.tripped));
  const nextLabel = next ? nextActionLabel(next, timezone, liveControl) : undefined;
  const status = nowStatus(snap, now, nextLabel);
  const power = livePower(snap?.telemetry);
  const kw = (value?: number) => value == null ? "—" : Math.abs(value).toFixed(1);
  return <div className="site-now">
    <div className="now-summary">
      <StatusLine severity={status.severity}>{status.text}</StatusLine>
      {unitPicker}
      <div className="now-kpis">
        <Kpi label="Solar" value={kw(power.solar)} unit="kW" status="generation" />
        <Kpi label="Home" value={kw(power.home)} unit="kW" />
        <Kpi label="Grid" value={kw(power.grid)} unit="kW" status={power.grid == null || Math.abs(power.grid) < 0.05 ? "idle" : power.grid < 0 ? "export" : "import"}
          delta={power.grid == null ? "" : Math.abs(power.grid) < 0.05 ? "Idle" : power.grid < 0 ? "Export ↓" : "Import ↑"} />
        <Kpi label="Battery" value={power.soc == null ? "—" : Math.round(power.soc)} unit="%"
          delta={power.battery == null ? undefined : `${power.battery > 0.02 ? "Charge" : power.battery < -0.02 ? "Discharge" : "Idle"} ${kw(power.battery)} kW`} />
      </div>
      <div className="now-totals"><TodayTotals energy={energy} /></div>
    </div>
    <section className="now-flow" aria-label="Live energy flow"><EnergyFlow snap={snap} /></section>
    <div className="now-sparkline">
      <button type="button" className="chart-link" data-no-swipe aria-label="24-hour power history" onClick={() => onTab?.("history")}>
        <span className="muted">Power · last 24 hours</span>
        <TimeSeries timezone={timezone} data={points.map((p) => ({ time: p.ts, Solar: p.pv, Inverter: p.inv }))}
          series={[{ name: "Solar", color: "var(--text-generation)" }, { name: "Inverter", color: "var(--text-import)" }]}
          withXAxis={false} withYAxis={false} withTooltip={false} withLegend={false} gridAxis="none" />
      </button>
      <AutomationSourceNotice state={history} role={me?.role} message="Historical telemetry is temporarily unavailable." />
    </div>
    <div className="now-next">
      {nextLabel && <button type="button" onClick={() => onTab?.("automation")}>Next: {nextLabel}</button>}
      <AutomationSourceNotice state={octopus} role={me?.role} message="Octopus events are temporarily unavailable." />
      <AutomationSourceNotice state={axle} role={me?.role} message="Axle events are temporarily unavailable." />
    </div>
  </div>;
}

export function TodayTotals({ energy }: { energy?: Async<SiteEnergyToday> }) {
  const me = useStore((s) => s.me);
  const totals = energy?.data;
  const kwh = (value: number | null | undefined) => value == null ? "—" : `${value.toFixed(1)} kWh`;
  return <div className="today-totals" aria-label="Today totals">
        {totals?.solar_generation_kwh != null && <span>Solar {kwh(totals.solar_generation_kwh)}</span>}
        {totals?.inverter_generation_kwh != null && <span>Generated {kwh(totals.inverter_generation_kwh)}</span>}
        {totals?.grid_consumption_kwh != null && <span>Imported {kwh(totals.grid_consumption_kwh)}</span>}
        {totals && <span>Faults {totals.fault_count}</span>}
        {energy && <AutomationSourceNotice state={energy} role={me?.role} message="Today's energy is temporarily unavailable." />}
      </div>;
}
