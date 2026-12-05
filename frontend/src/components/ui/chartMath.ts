import { siteDateTimeFormat, siteTimeZone } from "../../timezone";

/** A bounded set of evenly spaced ticks with a 1/2/5 × 10^n step. */
export function roundTicks(min: number, max: number, count = 5): number[] {
  if (!Number.isFinite(min) || !Number.isFinite(max)) return [0, 1];
  if (min > max) [min, max] = [max, min];
  if (min === max) {
    const padding = Math.abs(min) * 0.1 || 1;
    min -= padding;
    max += padding;
  }
  const rough = (max - min) / Math.max(1, count - 1);
  const power = 10 ** Math.floor(Math.log10(rough));
  const fraction = rough / power;
  const step = (fraction <= 1 ? 1 : fraction <= 2 ? 2 : fraction <= 5 ? 5 : 10) * power;
  const start = Math.floor(min / step);
  const end = Math.ceil(max / step);
  return Array.from({ length: end - start + 1 }, (_, i) => Number(((start + i) * step).toPrecision(12)));
}

export function timeLabel(timestamp: number, from: number, to: number, timezone?: string): string {
  const timeZone = siteTimeZone(timezone);
  const day = siteDateTimeFormat("en-GB", { timeZone, year: "numeric", month: "2-digit", day: "2-digit" });
  const acrossDays = day.format(from) !== day.format(to);
  const time = siteDateTimeFormat("en-GB", { timeZone, hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(timestamp);
  return acrossDays ? `${siteDateTimeFormat("en-GB", { timeZone, weekday: "short" }).format(timestamp)} ${time}` : time;
}
