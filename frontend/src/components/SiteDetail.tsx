import Loaded from "./Loaded";
import { useCallback, useEffect, useMemo, useState } from "react";
import { TimeSeries } from "./ui/TimeSeries";
import { SegmentedControl, Select } from "@mantine/core";
import type { Site } from "../types";
import type { Async } from "../hooks";
import { api, type FoxessSettings, type SiteEnergyToday, type HistoryResult } from "../api";
import { DASHBOARD_FIELDS, GRID_FIELDS, hasRecordedValue, historyToLivePoints, historyWindowSeconds } from "../history";
import { seedLiveHistory, siteUnits, useStore } from "../store";
import { useAsync } from "../hooks";
import SiteNow, { TodayTotals } from "./SiteNow";
import { resolveRange } from "../timeRange";
import { useUrlTimeRange } from "../useUrlTimeRange";
import { TimeRangeControl } from "./TimeRangeControl";

export default function SiteDetail({ site, tab = "now", timezone, settings = null, energy, onTab }: {
  site: Site; tab?: "now" | "history"; timezone?: string; settings?: FoxessSettings | null;
  energy?: Async<SiteEnergyToday>; onTab?: (tab: "history" | "automation") => void;
}) {
  const [chart, setChart] = useState("power");
  const [cells, setCells] = useState("voltage");
  const me = useStore((s) => s.me);
  const units = siteUnits(site);
  const [unitKey, setUnitKey] = useState<string>(units[0]?.key ?? "");
  const [range, setRange] = useUrlTimeRange({ kind: "relative", from: "now-24h", to: "now" });
  const [refreshMs, setRefreshMs] = useState<number | null>(null);
  const [tick, setTick] = useState(0);
  const onRefresh = useCallback(() => setTick((t) => t + 1), []);
  useEffect(() => {
    if (tab !== "now") return;
    const timer = window.setInterval(onRefresh, 30_000);
    return () => window.clearInterval(timer);
  }, [tab, onRefresh]);

  // Reset selection when switching to a site that lacks the current unit.
  useEffect(() => {
    const us = siteUnits(site);
    if (!us.some((u) => u.key === unitKey)) {
      setUnitKey(us[0]?.key ?? "");
    }
  }, [site, unitKey]);

  const unit = units.find((u) => u.key === unitKey) ?? units[0];
  const k = unit?.key ?? "";
  const snap = useStore((s) => s.latest[k]);
  const hist = useStore((s) => s.history[k]) ?? [];
  // Each refresh resolves relative ranges against a new clock reading.
  const selectedRange = useMemo(() => {
    const now = Date.now();
    return tab === "now" ? { from: now - 86400000, to: now } : resolveRange(range, now);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [range, tick, tab]);
  const fromMs = selectedRange?.from;
  const toMs = selectedRange?.to;
  const batteryId = unit?.kind === "battery" ? unit.id : undefined;
  // A rolling range resolves to different timestamps on each refresh. Its
  // selection identity stays fixed until the user chooses a site/unit/range.
  const historyIdentity = JSON.stringify([site.id, k, tab === "now" ? "now24h" : [range.kind, range.from, range.to]]);
  const historyState = useAsync(
    () => selectedRange
      ? api.history({
        site: site.id,
        battery: batteryId,
        fields: [...DASHBOARD_FIELDS],
        from_ms: selectedRange.from,
        to_ms: selectedRange.to,
        window_s: historyWindowSeconds(selectedRange.from, selectedRange.to),
      })
      : Promise.resolve<HistoryResult>({ status: "ready", points: [] }),
    [site.id, batteryId, fromMs, toMs, tick],
    historyIdentity,
  );
  const gridHistoryState = useAsync(
    () => selectedRange
      ? api.history({
        site: site.id,
        fields: [...GRID_FIELDS],
        from_ms: selectedRange.from,
        to_ms: selectedRange.to,
        window_s: historyWindowSeconds(selectedRange.from, selectedRange.to),
      })
      : Promise.resolve<HistoryResult>({ status: "ready", points: [] }),
    [site.id, fromMs, toMs, tick],
    historyIdentity,
  );
  const history = historyState.data;
  const rawPoints = history?.status === "ready" ? history.points : [];
  // Begin with this selection's response, then extend it with newer live
  // samples. A previous range's seeded buffer must not supply the new chart.
  const lastRecordedAt = rawPoints[rawPoints.length - 1]?.t;
  const powerPoints = lastRecordedAt === undefined ? [] : [
    ...historyToLivePoints(rawPoints),
    ...hist.filter((point) => point.ts > lastRecordedAt && point.ts >= fromMs && point.ts <= toMs),
  ];

  useEffect(() => {
    if (fromMs === undefined || toMs === undefined || history?.status !== "ready" || !k) return;
    seedLiveHistory(k, historyToLivePoints(history.points), toMs - fromMs);
  }, [history, k, fromMs, toMs]);

  if (tab === "now") return <SiteNow siteId={site.id} snap={snap} points={powerPoints} history={historyState}
    timezone={timezone} settings={settings} energy={energy} onTab={onTab}
    unitPicker={units.length > 1 ? <SegmentedControl aria-label="Telemetry unit" size="xs" value={unitKey}
      onChange={setUnitKey} data={units.map((u) => ({ value: u.key, label: u.name }))} /> : undefined} />;

  const powerSeries = [
    { name: "Solar", color: "var(--text-generation)", index: 0 },
    { name: "Inverter", color: "var(--text-import)", index: 1 },
  ].filter((item) => hasRecordedValue(rawPoints, item.index));
  const gridPoints = gridHistoryState.data?.status === "ready" ? gridHistoryState.data.points : [];
  const gridSeries = [
    { name: "Grid power (kW)", color: "var(--text-import)", index: 0 },
    { name: "Voltage (V)", color: "var(--text-attention)", index: 1, yAxisId: "right" },
  ].filter((item) => hasRecordedValue(gridPoints, item.index));
  const cellGroups = [
    { value: "voltage", label: "Voltage", unit: "mV", series: [{ name: "Minimum", index: 3, color: "var(--text-import)" }, { name: "Maximum", index: 4, color: "var(--text-generation)" }] },
    { value: "temperature", label: "Temperature", unit: "°C", series: [{ name: "Minimum", index: 5, color: "var(--text-import)" }, { name: "Maximum", index: 6, color: "var(--text-attention)" }] },
    { value: "balancing", label: "Balancing", unit: "cells", series: [{ name: "Balancing cells", index: 7, color: "var(--text-primary)" }] },
  ].map((group) => ({ ...group, series: group.series.filter((item) => hasRecordedValue(rawPoints, item.index)) })).filter((group) => group.series.length);
  const options = [
    ...(powerSeries.length ? [{ value: "power", label: "Power" }] : []),
    ...(hasRecordedValue(rawPoints, 2) ? [{ value: "battery", label: "Battery" }] : []),
    ...(gridSeries.length ? [{ value: "grid", label: "Grid" }] : []),
    ...(cellGroups.length ? [{ value: "cells", label: "Cells" }] : []),
  ];
  const active = options.some((option) => option.value === chart) ? chart : options[0]?.value;
  const cellGroup = cellGroups.find((group) => group.value === cells) ?? cellGroups[0];
  const points = active === "grid" ? gridPoints : rawPoints;
  const series = active === "power" ? powerSeries : active === "grid" ? gridSeries : active === "battery"
    ? [{ name: "SoC", color: "var(--text-generation)", index: 2 }] : cellGroup?.series ?? [];
  const data = points.map((point) => Object.fromEntries([["time", point.t], ...series.map((item) => [item.name,
    point.v[item.index] == null ? null : active === "power" ? point.v[item.index]! / 1000 : point.v[item.index]])]));
  const chartState = active === "grid" ? gridHistoryState : historyState;
  return <div className="fitted-page history-page">
    <TimeRangeControl value={range} onChange={setRange} refreshMs={refreshMs} onRefreshChange={setRefreshMs} onRefresh={onRefresh} />
    <TodayTotals energy={energy} />
    <div className="fixed-toolbar">
      {options.length > 0 && <SegmentedControl aria-label="History chart" value={active} onChange={setChart} data={options} />}
      {units.length > 1 && <Select aria-label="Telemetry unit" value={unitKey} onChange={(value) => setUnitKey(value ?? "")} data={units.map((u) => ({ value: u.key, label: u.name }))} />}
    </div>
    {active === "cells" && cellGroups.length > 1 && <SegmentedControl aria-label="Cell measurement" value={cellGroup?.value} onChange={setCells} data={cellGroups.map(({ value, label }) => ({ value, label }))} />}
    <div className="history-chart fitted-loaded" data-no-swipe>
      <Loaded state={chartState} role={me?.role} errorMessage="Historical telemetry is temporarily unavailable.">
        {() => series.length ? <TimeSeries timezone={timezone} data={data} series={series} withLegend
          yAxisLabel={active === "power" || active === "grid" ? "kW" : active === "battery" ? "%" : cellGroup?.unit}
          withRightYAxis={active === "grid" && gridSeries.some((item) => item.yAxisId === "right")} rightYAxisLabel="V" />
          : <p className="muted">{historyState.data?.status === "not_configured" ? "Historical telemetry is not enabled for this server." : "No readings were recorded for this range."}</p>}
      </Loaded>
    </div>
  </div>;
}
