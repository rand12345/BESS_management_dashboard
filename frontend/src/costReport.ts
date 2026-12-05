import { api, type PlantReport, type ReportResult } from "./api";

export type CostReport = {
  connected: boolean; period_label: string; tariff_name: string; offpeak_window: string; assumed: boolean;
  imp: number; load: number; pv: number; solar_used: number; battery_peak_kwh: number;
  battery_peak_share: number; offpeak_share: number; saving_p?: number; saving_pct?: number;
  solar_value_p?: number; battery_value_p?: number; happy_hour_value_p?: number;
  average_p?: number; peak_rate?: number;
  coverage: { present: number; expected: number; meter: number; foxess: number; priced: number };
};
export type CostReportResult = Exclude<ReportResult, { status: "ready" }> |
  { status: "ready"; report: PlantReport & { cost?: CostReport } };

export async function getCostReport(site: string, range: { from_ms: number; to_ms: number; narrative: boolean }): Promise<CostReportResult> {
  return api.report(site, range);
}

export const REPORT_PRESETS = [
  { value: "24h", label: "Last 24 hours", hours: 24 },
  { value: "7d", label: "Last week", hours: 168 },
  { value: "30d", label: "Last 30 days", hours: 720 },
] as const;
export function reportPreset(value: string, now = Date.now()): { from: number; to: number } | null {
  const preset = REPORT_PRESETS.find(p => p.value === value);
  return preset ? { from: now - preset.hours * 3_600_000, to: now } : null;
}
