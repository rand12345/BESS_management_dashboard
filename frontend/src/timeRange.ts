import dayjs from "dayjs";
import type { ManipulateType, OpUnitType } from "dayjs";

export type TimeRange =
  | { kind: "relative"; from: string; to: string }
  | { kind: "absolute"; from: number; to: number };

export type ResolvedRange = { from: number; to: number };

const UNITS: Record<string, ManipulateType & OpUnitType> = {
  s: "second", m: "minute", h: "hour", d: "day",
  w: "week", M: "month", y: "year",
};

/** Parse an offset from now, optionally snapped to the start of a local-time unit. */
export function parseTimeExpr(expr: string, now: number): number {
  const match = /^now(?:([+-])(\d+)([smhdwMy]))?(?:\/([smhdwMy]))?$/.exec(expr);
  if (!match || match[0] !== expr || !Number.isFinite(now)) {
    throw new Error(`Invalid time expression "${expr}". Use now, now-6h, or now/d.`);
  }
  let date = dayjs(now);
  if (match[1]) {
    const amount = Number(match[2]);
    if (!Number.isSafeInteger(amount)) throw new Error(`Invalid offset in "${expr}".`);
    date = date.add(match[1] === "-" ? -amount : amount, UNITS[match[3]]);
  }
  if (match[4]) date = date.startOf(UNITS[match[4]]);
  if (!date.isValid()) throw new Error(`Time expression "${expr}" is outside the supported date range.`);
  return date.valueOf();
}

/** Resolve both expressions against the same clock, rejecting empty/reversed windows. */
export function resolveRange(r: TimeRange, now: number = Date.now()): ResolvedRange {
  const from = r.kind === "relative" ? parseTimeExpr(r.from, now) : r.from;
  const to = r.kind === "relative" ? parseTimeExpr(r.to, now) : r.to;
  if (!Number.isFinite(from) || !Number.isFinite(to) ||
      !dayjs(from).isValid() || !dayjs(to).isValid()) {
    throw new Error("Choose valid From and To dates.");
  }
  if (from >= to) throw new Error("From must be earlier than To.");
  return { from, to };
}

export const QUICK_RANGES: { label: string; range: TimeRange }[] = [
  ...[
    [5, "m", "minutes"], [15, "m", "minutes"], [30, "m", "minutes"],
    [1, "h", "hour"], [3, "h", "hours"], [6, "h", "hours"],
    [12, "h", "hours"], [24, "h", "hours"],
    [2, "d", "days"], [7, "d", "days"], [30, "d", "days"],
  ].map(([amount, unit, label]) => ({
    label: `Last ${amount} ${label}`,
    range: { kind: "relative" as const, from: `now-${amount}${unit}`, to: "now" },
  })),
  { label: "Today", range: { kind: "relative", from: "now/d", to: "now" } },
  { label: "Yesterday", range: { kind: "relative", from: "now-1d/d", to: "now/d" } },
  { label: "This week", range: { kind: "relative", from: "now/w", to: "now" } },
];

export function rangeLabel(r: TimeRange): string {
  if (r.kind === "absolute") {
    return `${dayjs(r.from).format("D MMM HH:mm")} → ${dayjs(r.to).format("D MMM HH:mm")}`;
  }
  const quick = QUICK_RANGES.find(({ range }) => range.from === r.from && range.to === r.to);
  if (quick) return quick.label;
  const offset = /^now-(\d+)([smhdwMy])$/.exec(r.from);
  if (r.to === "now" && offset) {
    const unit = UNITS[offset[2]];
    return `Last ${offset[1]} ${unit}${Number(offset[1]) === 1 ? "" : "s"}`;
  }
  return `${r.from} → ${r.to}`;
}

/** Absolute output also lets chart zoom set the model directly in a later slice. */
export function zoomOut(r: TimeRange, now: number = Date.now()): TimeRange {
  const { from, to } = resolveRange(r, now);
  const halfSpan = (to - from) / 2;
  return { kind: "absolute", from: from - halfSpan, to: to + halfSpan };
}
