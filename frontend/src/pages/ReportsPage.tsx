import { useEffect, useState } from "react";
import dayjs from "dayjs";
import { DatePickerInput } from "@mantine/dates";
import { Alert, Button, Select, Text } from "@mantine/core";
import { api, type FieldStats } from "../api";
import { fieldMeta, formatStatistic } from "../history";
import { useAsync } from "../hooks";
import Loaded from "../components/Loaded";
import { useStore } from "../store";
import { routeScope } from "../route";
import { Kpi } from "../components/ui/Kpi";
import { Pager, usePagedList } from "../components/ui/Pager";
import { Sheet } from "../components/ui/Sheet";
import { TextPages } from "../components/ui/TextPages";
import { CostPerformance } from "../components/CostPerformance";
import { getCostReport, REPORT_PRESETS, reportPreset, type CostReportResult } from "../costReport";

type DateRange = [Date | null, Date | null];

function reportRangeMs(range: DateRange): { from: number; to: number } | null {
  const [from, to] = range;
  if (!from || !to) return null;
  return {
    from: dayjs(from).startOf("day").valueOf(),
    to: dayjs(to).endOf("day").valueOf(),
  };
}

function formatPeriodGeneration(stats: FieldStats, field: string): string {
  if (stats.count === 0) return "not recorded";
  if (stats.delta === null) return "unavailable";
  return `${formatStatistic(stats.delta, field, stats.count)} generated`;
}

function ReportState({ result }: { result: CostReportResult | null }) {
  const [detail, setDetail] = useState<string | null>(null);
  const [narrative, setNarrative] = useState(false);
  const report = result?.status === "ready" ? result.report : null;
  const allEntries = Object.entries(report?.stats ?? {});
  const recorded = ([, stats]: [string, FieldStats]) => stats.count > 0 &&
    (stats.classification === "cumulative" ? stats.delta != null : stats.last != null);
  const entries = allEntries.filter(recorded);
  const missing = [...new Set(allEntries.filter((entry) => !recorded(entry)).map(([field]) =>
    field === "cell_mv_min" || field === "cell_mv_max" ? "cell voltages" : (fieldMeta[field]?.label ?? field).toLowerCase()))];
  const metricRows = Array.from({ length: Math.ceil(entries.length / 2) }, (_, i) => entries.slice(i * 2, i * 2 + 2));
  const paged = usePagedList(metricRows, 112, 56, JSON.stringify([report?.plant, report?.from_ms, report?.to_ms, entries.map(([field]) => field)]));
  if (result === null) return <Text c="dimmed">Loading report…</Text>;
  if (result.status === "not_configured") return <Alert color="yellow" title="Historical reports are unavailable">The history store is not enabled for this server.</Alert>;
  if (result.status === "upstream_error") return <p className="muted">Reports are temporarily unavailable.</p>;
  const stats = detail ? report?.stats[detail] : null;
  return <div className="report-body">
    {missing.length > 0 && <p className="muted report-missing">Not recorded: {missing.join(", ")}</p>}
    <div className="report-metrics paged-region" ref={paged.ref}>
      {entries.length ? <div className="report-kpis">{paged.items.flat().map(([field, stats]) =>
        <button type="button" className="report-kpi" key={field} onClick={() => setDetail(field)} aria-label={`Statistics for ${fieldMeta[field]?.label ?? field}`}>
          <Kpi label={fieldMeta[field]?.label ?? field} value={stats.classification === "cumulative" ? formatPeriodGeneration(stats, field) : formatStatistic(stats.last, field, stats.count)}
            delta={stats.classification === "instantaneous" ? `Mean ${formatStatistic(stats.mean, field, stats.count)}` : `${stats.count.toLocaleString("en-GB")} samples`} />
        </button>)}</div> : <p className="muted">No statistics recorded for this range.</p>}
      <Pager total={entries.length} page={paged.page} pageSize={paged.pageSize * 2} onChange={paged.setPage} />
    </div>
    <div className="report-alerts" aria-label="Alert summary">{Object.values(report?.alert_counts ?? {}).every((count) => count === 0)
      ? <span className="muted">No alert incidents were recorded for this range.</span>
      : Object.entries(report?.alert_counts ?? {}).map(([severity, count]) => <span key={severity}>{severity}: {count.toLocaleString("en-GB")}</span>)}</div>
    {report?.cost && <CostPerformance cost={report.cost} />}
    <div className="report-narrative"><h2>AI narrative</h2>{report?.narrative
      ? <><p className="clamped">{report.narrative}</p><Button variant="subtle" onClick={() => setNarrative(true)}>Read more</Button></>
      : <p className="muted">A narrative is not available. The recorded figures above are complete.</p>}</div>
    <Sheet opened={!!stats} onClose={() => setDetail(null)} title={detail ? fieldMeta[detail]?.label ?? detail : "Statistics"}>
      {stats && detail && <dl className="detail-fields">{Object.entries({
        "Generated in period": stats.classification === "cumulative" ? formatPeriodGeneration(stats, detail) : "—",
        Minimum: stats.classification === "instantaneous" ? formatStatistic(stats.min, detail, stats.count) : "—",
        Maximum: stats.classification === "instantaneous" ? formatStatistic(stats.max, detail, stats.count) : "—",
        Mean: stats.classification === "instantaneous" ? formatStatistic(stats.mean, detail, stats.count) : "—",
        Last: stats.classification === "instantaneous" ? formatStatistic(stats.last, detail, stats.count) : "—",
        Samples: stats.count === 0 ? "not recorded" : stats.count.toLocaleString("en-GB"),
      }).map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value}</dd></div>)}</dl>}
    </Sheet>
    <Sheet opened={narrative} onClose={() => setNarrative(false)} title="AI narrative"><TextPages text={report?.narrative ?? ""} /></Sheet>
  </div>;
}

/** Reports are persisted facts first; the optional narrative never hides them. */
export default function ReportsPage() {
  const me = useStore((s) => s.me);
  const topology = useStore((s) => s.sites);
  const scope = me ? routeScope(me, topology) : null;
  const plants = useAsync(() => api.plants(), []);
  const [site, setSite] = useState<string | null>(null);
  const [preset, setPreset] = useState<string | null>("7d");
  const [presetRange, setPresetRange] = useState(() => reportPreset("7d")!);
  const [range, setRange] = useState<DateRange>(() => [
    dayjs().subtract(7, "day").toDate(),
    new Date(),
  ]);
  const selectedRange = preset ? presetRange : reportRangeMs(range);
  const report = useAsync(
    () => site && selectedRange
      ? getCostReport(site, { from_ms: selectedRange.from, to_ms: selectedRange.to, narrative: true })
      : Promise.resolve<CostReportResult>({ status: "ready", report: {
        plant: "",
        from_ms: 0,
        to_ms: 0,
        stats: {},
        alert_counts: {},
        narrative: null,
      } }),
    [site, selectedRange?.from, selectedRange?.to],
    JSON.stringify([site, selectedRange?.from, selectedRange?.to]),
  );

  const scopedPlants = (plants.data ?? []).filter((plant) => scope?.sites.includes(plant.id));
  const visibleSite = scopedPlants.some((plant) => plant.id === site) ? site : scopedPlants[0]?.id ?? null;
  useEffect(() => {
    if (site !== visibleSite) setSite(visibleSite);
  }, [site, visibleSite]);

  return (
    <div className="fitted-page reports-page">
      <h1 className="page-title">Reports</h1>
      <div className="fixed-toolbar report-filters">
        <Select
          label="Site"
          placeholder="Choose a site"
          data={scopedPlants.map((plant) => ({ value: plant.id, label: plant.name }))}
          value={site}
          onChange={setSite}
          disabled={plants.loading}
          error={plants.error ? "Could not load sites" : undefined}
        />
        <Select label="Report range" aria-label="Report range" value={preset ?? "custom"}
          data={[...REPORT_PRESETS.map(({ value, label }) => ({ value, label })), { value: "custom", label: "Custom dates" }]}
          allowDeselect={false} onChange={(value) => { const next = reportPreset(value ?? "7d"); setPreset(next ? value : null); if (next) setPresetRange(next); }} />
        <DatePickerInput
          type="range"
          label="Report date range"
          placeholder="Choose start and end dates"
          value={range}
          maxDate={new Date()}
          valueFormat="D MMM YYYY"
          onChange={(next) => { setPreset(null); setRange(next); }}
        />
        {site && selectedRange && report.data?.status === "ready" && !report.loading && (
          <Button
            component="a"
            href={api.reportCsvUrl(site, selectedRange.from, selectedRange.to)}
            download
          >
            Export CSV
          </Button>
        )}
      </div>
      {!site ? (
        <p className="muted">Choose a site to view its recorded report.</p>
      ) : !selectedRange ? (
        <p className="muted">Choose both dates to build a report.</p>
      ) : (
        <div className="report-content fitted-loaded"><Loaded state={report} role={me?.role} errorMessage="Reports are temporarily unavailable.">
          {(result) => <ReportState result={result} />}
        </Loaded></div>
      )}
    </div>
  );
}
