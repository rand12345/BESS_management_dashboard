import { siteDateTimeFormat } from "./timezone";
import type { OctopusEvent, OctopusEventKind, OctopusScheduleIntent } from "./api";

const KIND_LABELS: Record<OctopusEventKind, string> = {
  free_electricity: "Free Electricity",
  saving_session_turn_down: "Power Down / Saving Session",
  saving_session_turn_up: "Power Up / Saving Session",
  weekend_happy_hour: "Weekend Happy Hour",
  import_incentive: "Import incentive",
  export_incentive: "Export incentive",
  demand_turn_down: "Demand turn-down",
  demand_turn_up: "Demand turn-up",
};

const WORK_MODE_LABELS: Record<Extract<OctopusScheduleIntent, { type: "group" }>["work_mode"], string> = {
  SelfUse: "Self Use",
  Feedin: "Feed-in",
  Backup: "Backup",
  ForceCharge: "Force Charge",
  ForceDischarge: "Force Discharge",
};

export function octopusKindLabel(kind: OctopusEventKind): string {
  return KIND_LABELS[kind];
}

export function octopusKindColor(kind: OctopusEventKind): string {
  switch (kind) {
    case "import_incentive":
    case "demand_turn_up":
    case "free_electricity":
    case "saving_session_turn_up":
      return "energy";
    case "export_incentive":
    case "demand_turn_down":
    case "saving_session_turn_down":
      return "orange";
    case "weekend_happy_hour":
      return "grape";
  }
}

export function workModeLabel(
  mode: Extract<OctopusScheduleIntent, { type: "group" }>["work_mode"],
): string {
  return WORK_MODE_LABELS[mode];
}

function localDayKey(date: Date, timeZone?: string): string {
  return siteDateTimeFormat("en-CA", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    timeZone,
  }).format(date);
}

export function formatOctopusEventWindow(
  startMs: number,
  endMs: number,
  locale?: string,
  timeZone?: string,
): string {
  const start = new Date(startMs);
  const end = new Date(endMs);
  const dayAndTime = siteDateTimeFormat(locale ?? "en-GB", {
    weekday: "short",
    day: "numeric",
    month: "short",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
    timeZone,
  });
  const time = siteDateTimeFormat(locale ?? "en-GB", {
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
    timeZone,
  });
  return localDayKey(start, timeZone) === localDayKey(end, timeZone)
    ? `${dayAndTime.format(start)}–${time.format(end)}`
    : `${dayAndTime.format(start)}–${dayAndTime.format(end)}`;
}

export function weekendSlotDays(events: OctopusEvent[], timeZone: string) {
  const groups = new Map<string, { day: string; slots: OctopusEvent[] }>();
  for (const event of events.filter((e) => e.kind === "weekend_happy_hour")
    .sort((a, b) => a.start_ms - b.start_ms)) {
    const date = new Date(event.start_ms);
    const key = localDayKey(date, timeZone);
    if (!groups.has(key)) {
      groups.set(key, {
        day: siteDateTimeFormat("en-GB", {
          weekday: "long", day: "numeric", month: "short", year: "numeric", timeZone,
        }).format(date),
        slots: [],
      });
    }
    groups.get(key)!.slots.push(event);
  }
  return [...groups.values()];
}

export function formatOctopusSlotTime(startMs: number, endMs: number, timeZone: string): string {
  const start = new Date(startMs);
  const end = new Date(endMs);
  if (localDayKey(start, timeZone) !== localDayKey(end, timeZone)) {
    return formatOctopusEventWindow(startMs, endMs, "en-GB", timeZone);
  }
  const offset = (date: Date) => siteDateTimeFormat("en-GB", {
    timeZone, timeZoneName: "longOffset",
  }).formatToParts(date).find((part) => part.type === "timeZoneName")?.value;
  const clock = siteDateTimeFormat("en-GB", {
    hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone,
    ...(offset(start) !== offset(end) ? { timeZoneName: "short" as const } : {}),
  });
  return `${clock.format(start)}–${clock.format(end)}`;
}

export function formatOctopusCheckedAt(timeMs: number, timeZone: string): string {
  return siteDateTimeFormat("en-GB", {
    day: "numeric", month: "short", hour: "2-digit", minute: "2-digit",
    hourCycle: "h23", timeZone, timeZoneName: "short",
  }).format(new Date(timeMs));
}

export function lastBookingAttempt(event: OctopusEvent): string | null {
  if (!event.refusal || event.octopus_confirmed) return null;
  if (event.provider !== "octopus") return `Last attempt: ${event.refusal.message}`;
  if (event.refusal.code === "OE-1310") return "Last attempt: insufficient tokens";
  if (event.refusal.code === "OE-1308") return "Last attempt: account not eligible";
  return "Last attempt declined by Octopus";
}

export function browserTimeZoneLabel(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone || "browser local time";
}

export function formatScheduleWindow(
  group: Extract<OctopusScheduleIntent, { type: "group" }>,
): string {
  const clock = (hour: number, minute: number) =>
    `${String(hour).padStart(2, "0")}:${String(minute).padStart(2, "0")}`;
  return `${clock(group.start_hour, group.start_minute)}–${clock(group.end_hour, group.end_minute)}`;
}

export function noActionReason(kind: OctopusEventKind): string {
  if (kind === "saving_session_turn_down") {
    return "Deliberately leave the inverter unchanged: charging during a Power Down session would forfeit the reward.";
  }
  if (kind === "weekend_happy_hour") {
    return "Deliberately leave the inverter unchanged for this Weekend Happy Hour.";
  }
  return "The site policy deliberately plans no inverter change for this event.";
}

export function formatWatts(watts: number): string {
  return `${new Intl.NumberFormat(undefined, { maximumFractionDigits: 0 }).format(watts)} W`;
}

export function bookedNoActionMessage(event: OctopusEvent): string | null {
  if (event.finished || !event.joined || !event.octopus_confirmed || event.intent_error || event.intended_action?.type !== "no_action") return null;
  if (event.kind === "weekend_happy_hour") return "Booked — no charge will be scheduled";
  if (event.kind === "saving_session_turn_down" || event.kind === "saving_session_turn_up") return "Joined — no inverter change will be made";
  return null;
}

