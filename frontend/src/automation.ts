import type { AxleEvent, FoxessScheduleGroup, FoxessSettings, OctopusEvent, OctopusEventsResult } from "./api";
import { formatOctopusSlotTime, lastBookingAttempt, octopusKindLabel, workModeLabel } from "./octopusEvents";
import { periodLabel } from "./scheduler";
import { siteDateTimeFormat } from "./timezone";
import type { Status } from "./theme";

export function dayKey(ms: number, timezone?: string): string {
  const parts = siteDateTimeFormat("en-GB", { timeZone: timezone, year: "numeric", month: "2-digit", day: "2-digit" }).formatToParts(ms);
  return ["year", "month", "day"].map((type) => parts.find((p) => p.type === type)!.value).join("-");
}

export function shiftDay(day: string, offset: number): string {
  const date = new Date(`${day}T12:00:00Z`);
  date.setUTCDate(date.getUTCDate() + offset);
  return date.toISOString().slice(0, 10);
}

/** Resolve a wall clock independently on each date. Folds use the first
 * occurrence; nonexistent spring clocks advance to the next valid minute. */
const wallClockCache = new Map<string, Map<number, number>>();
export function wallTime(day: string, hour: number, minute: number, timezone?: string): number {
  const key = `${day}/${timezone}`;
  let times = wallClockCache.get(key);
  if (!times) {
    times = new Map();
    const noon = Date.parse(`${day}T12:00:00Z`);
    const formatter = siteDateTimeFormat("en-GB", { timeZone: timezone, year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
    for (let ms = noon - 30 * 3600000; ms <= noon + 30 * 3600000; ms += 60000) {
      const parts = formatter.formatToParts(ms);
      const part = (type: string) => parts.find((p) => p.type === type)!.value;
      if (`${part("year")}-${part("month")}-${part("day")}` !== day) continue;
      const clock = Number(part("hour")) * 60 + Number(part("minute"));
      if (!times.has(clock)) times.set(clock, ms);
    }
    if (wallClockCache.size >= 12) wallClockCache.delete(wallClockCache.keys().next().value!);
    wallClockCache.set(key, times);
  }
  for (let clock = hour * 60 + minute; clock < 1440; clock++) {
    const ms = times.get(clock);
    if (ms != null) return ms;
  }
  return Infinity;
}

export type AutomationItem = {
  id: string; source: "scheduler" | "octopus" | "axle" | "refusal";
  start: number; end: number; label: string; status: Status;
  group?: FoxessScheduleGroup; groupIndex?: number; event?: OctopusEvent;
  refusals?: OctopusEvent[];
};

export function schedulerLabel(group: FoxessScheduleGroup): string {
  const mode = group.work_mode.replace(/([a-z])([A-Z])/g, "$1 $2");
  return `${periodLabel(group)} ${mode}${group.force_power_w == null ? "" : ` ${(group.force_power_w / 1000).toLocaleString("en-GB", { maximumFractionDigits: 1 })} kW`}${group.target_soc_pct == null ? "" : ` → ${group.target_soc_pct}%`}${group.temporary ? " · temporary, remove today" : ""}`;
}

export function schedulerOccurrences(settings: FoxessSettings | null, now: number, timezone?: string): AutomationItem[] {
  const day = dayKey(now, timezone);
  return [day, shiftDay(day, 1)].flatMap((date) => (settings?.groups ?? []).map((group, groupIndex) => ({
    id: `scheduler-${date}-${groupIndex}`, source: "scheduler" as const, group, groupIndex,
    start: wallTime(date, group.start_hour, group.start_minute, timezone),
    end: wallTime(date, group.end_hour, group.end_minute, timezone),
    label: schedulerLabel(group),
    status: (group.work_mode === "ForceCharge" ? "import" : group.work_mode === "ForceDischarge" ? "export" : "idle") as Status,
  })));
}

export function refusalGroups(events: OctopusEvent[], timezone: string): AutomationItem[] {
  const groups = new Map<string, OctopusEvent[]>();
  for (const event of events) {
    const reason = lastBookingAttempt(event);
    if (!reason || event.finished) continue;
    // Collapse a reason on the same site-local event day, never unrelated days.
    const key = `${dayKey(event.start_ms, timezone)}/${event.refusal!.operation}/${event.refusal!.code}`;
    groups.set(key, [...(groups.get(key) ?? []), event]);
  }
  return [...groups.entries()].map(([id, refused]) => {
    const last = Math.max(...refused.map((e) => e.refusal!.last_ms));
    const reason = lastBookingAttempt(refused[0])!.replace(/^Last attempt: /, "");
    const time = siteDateTimeFormat("en-GB", { timeZone: timezone, hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(last);
    return { id: `refusal-${id}`, source: "refusal", start: Math.min(...refused.map((e) => e.start_ms)),
      end: Math.max(...refused.map((e) => e.end_ms)), status: "attention", refusals: refused,
      label: `${refused.length} ${refused.length === 1 ? "slot" : "slots"} not booked — ${reason} · last tried ${time}` };
  });
}

export function eventItems(octopus: OctopusEventsResult | null, axle: AxleEvent[] = []): AutomationItem[] {
  const ready = octopus?.status === "ready" ? octopus : null;
  return [
    ...(ready?.events ?? []).map((event): AutomationItem => ({
      id: `octopus-${event.code}`, source: "octopus", event, start: event.start_ms, end: event.end_ms,
      label: octopusKindLabel(event.kind), status: event.finished ? "idle" : event.write_failure ? "fault"
        : lastBookingAttempt(event) ? "attention" : event.joined && event.octopus_confirmed ? "generation" : "idle",
    })),
    ...axle.map((event, index): AutomationItem => ({ id: `axle-${event.start_ms}-${index}`, source: "axle",
      start: event.start_ms, end: event.end_ms,
      label: `Axle ${event.direction === "export" ? "discharge" : "charge"} · ${event.opted_out ? "Opted out" : event.state}`,
      status: event.opted_out || event.state === "ended" ? "idle" : event.direction === "export" ? "export" : "import" })),
  ];
}

export function mergeAutomation(settings: FoxessSettings | null, octopus: OctopusEventsResult | null,
  axle: AxleEvent[], now: number, timezone: string): AutomationItem[] {
  const occurrences = schedulerOccurrences(settings, now, timezone);
  const seen = new Set<number>();
  const schedules = occurrences.filter((item) => {
    if (item.end < now || seen.has(item.groupIndex!)) return false;
    seen.add(item.groupIndex!); return true;
  });
  const events = eventItems(octopus, axle).filter((item) => !item.event || !lastBookingAttempt(item.event) || item.event.finished);
  const refusals = refusalGroups(octopus?.status === "ready" ? octopus.events : [], timezone);
  return [...schedules, ...events, ...refusals].sort((a, b) => a.start - b.start || a.id.localeCompare(b.id));
}

export function intentLine(event: OctopusEvent, dryRun: boolean): string | null {
  if (event.finished || !(event.intended_action || (event.joined && event.octopus_confirmed))) return null;
  return dryRun ? "Inverter changes off" : event.intended_action?.type === "group"
    ? `${workModeLabel(event.intended_action.work_mode)} planned` : "No automatic inverter change";
}

export function nextAutomation(settings: FoxessSettings | null, octopus: OctopusEventsResult | null,
  axle: AxleEvent[], now: number, timezone: string): AutomationItem | undefined {
  const schedules = settings?.scheduler_enabled ? schedulerOccurrences(settings, now, timezone) : [];
  return [...schedules, ...eventItems(octopus, axle)].filter((item) => item.end > now
    && (item.source !== "axle" || item.status !== "idle")
    && (!item.event || (!item.event.finished && !lastBookingAttempt(item.event)
      && (item.event.kind !== "weekend_happy_hour" || (item.event.joined && item.event.octopus_confirmed)))))
    .sort((a, b) => a.start - b.start)[0];
}

export function nextActionLabel(item: AutomationItem, timezone: string, liveControl = true): string {
  const mode = item.group?.work_mode ?? (liveControl && item.event?.intended_action?.type === "group" ? item.event.intended_action.work_mode : null);
  const action = mode === "ForceCharge" ? "Charging" : mode === "ForceDischarge" ? "Discharging" : item.label;
  const day = siteDateTimeFormat("en-GB", { weekday: "short", timeZone: timezone }).format(item.start);
  return `${action} ${day} ${formatOctopusSlotTime(item.start, item.end, timezone)}`;
}
