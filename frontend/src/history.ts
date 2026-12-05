/** Pure history-view helpers. Kept separate so range, gap, and missing-value
 * behaviour can be tested without mounting a chart. */

export type HistoryPoint = { t: number; v: Array<number | null> };

export type LivePoint = {
  ts: number;
  pv: number | null;
  soc: number | null;
  inv: number | null;
};

export const POWER_FIELDS = ["pv_power_w", "inverter_power_w", "battery_soc_pct"] as const;
export const BATTERY_FIELDS = [
  "cell_mv_min",
  "cell_mv_max",
  "temp_min_c",
  "temp_max_c",
  "balancing_cells",
] as const;
export const DASHBOARD_FIELDS = [...POWER_FIELDS, ...BATTERY_FIELDS] as const;
export const GRID_FIELDS = ["meterPower", "RVolt"] as const;

/**
 * Cloud sources poll once a minute. Keep at most 720 buckets: it preserves
 * useful detail for short ranges while preventing long ranges from fetching
 * tens of thousands of 60-second rows.
 */
export function historyWindowSeconds(fromMs: number, toMs: number): number {
  const spanSeconds = Math.max(1, Math.ceil((toMs - fromMs) / 1_000));
  return Math.max(60, Math.ceil(spanSeconds / 720 / 60) * 60);
}

/** A live buffer follows the chosen time window and source cadence, not a
 * fixed sample count (cloud telemetry is normally one sample per minute). */
export function liveBufferCapacity(windowMs: number, cadenceMs: number): number {
  return Math.max(1, Math.ceil(windowMs / Math.max(1, cadenceMs)) + 1);
}

/** Later points win at a matching timestamp; null remains a deliberate gap. */
export function mergeLivePoints(
  base: LivePoint[],
  incoming: LivePoint[],
  capacity: number,
): LivePoint[] {
  const byTimestamp = new Map<number, LivePoint>();
  for (const point of base) byTimestamp.set(point.ts, point);
  for (const point of incoming) byTimestamp.set(point.ts, point);
  return [...byTimestamp.values()].sort((a, b) => a.ts - b.ts).slice(-capacity);
}

export function historyToLivePoints(points: HistoryPoint[]): LivePoint[] {
  return points.map((point) => ({
    ts: point.t,
    // Power is stored in watts but charted in kW. A null is a gap, never 0.
    pv: point.v[0] === null || point.v[0] === undefined ? null : point.v[0] / 1_000,
    inv: point.v[1] === null || point.v[1] === undefined ? null : point.v[1] / 1_000,
    soc: point.v[2] ?? null,
  }));
}

export function hasRecordedValue(points: HistoryPoint[], index: number): boolean {
  return points.some((point) => point.v[index] !== null && point.v[index] !== undefined);
}

export type Statistic = {
  min: number | null;
  max: number | null;
  mean: number | null;
  last: number | null;
  count: number;
};

export const fieldMeta: Record<string, { label: string; unit: string; digits: number }> = {
  generation: { label: "Total generation", unit: "kWh", digits: 2 },
  generationToday: { label: "Generation today", unit: "kWh", digits: 2 },
  pv_power_w: { label: "PV power", unit: "W", digits: 0 },
  inverter_power_w: { label: "Inverter power", unit: "W", digits: 0 },
  battery_power_w: { label: "Battery power", unit: "W", digits: 0 },
  battery_soc_pct: { label: "Battery SoC", unit: "%", digits: 1 },
  RVolt: { label: "Grid voltage", unit: "V", digits: 1 },
  meterPower: { label: "Grid power", unit: "kW", digits: 2 },
  gridConsumptionPower: { label: "Grid import power", unit: "kW", digits: 2 },
  feedinPower: { label: "Grid export power", unit: "kW", digits: 2 },
  RFreq: { label: "Grid frequency", unit: "Hz", digits: 2 },
  cell_mv_min: { label: "Minimum cell voltage", unit: "mV", digits: 0 },
  cell_mv_max: { label: "Maximum cell voltage", unit: "mV", digits: 0 },
  temp_min_c: { label: "Minimum temperature", unit: "°C", digits: 1 },
  temp_max_c: { label: "Maximum temperature", unit: "°C", digits: 1 },
  balancing_cells: { label: "Balancing cells", unit: "cells", digits: 0 },
};

export function formatStatistic(value: number | null, field: string, count: number): string {
  if (count === 0 || value === null) return "not recorded";
  const meta = fieldMeta[field] ?? { label: field, unit: "", digits: 2 };
  return `${value.toLocaleString("en-GB", {
    minimumFractionDigits: meta.digits,
    maximumFractionDigits: meta.digits,
  })}${meta.unit ? ` ${meta.unit}` : ""}`;
}
