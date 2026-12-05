import type { FoxessScheduleGroup } from "./api";

/** A NumberInput may emit a string while its value is incomplete. Preserve it
 * in the draft rather than coercing `null` to 0 or letting a minimum clamp
 * replace a value the owner has not entered. */
export type SchedulerNumberInput = number | string | null;

export function schedulerNumberInputValue(
  next: number | string | null | undefined,
): SchedulerNumberInput {
  return next == null || next === "" ? null : next;
}

export function schedulerOptionalNumber(value: SchedulerNumberInput): number | null {
  if (value === null || value === "") return null;
  return typeof value === "number" ? value : Number(value);
}

export const SCHEDULER_WORK_MODES = [
  "SelfUse",
  "Feedin",
  "Backup",
  "ForceCharge",
  "ForceDischarge",
] as const;

export type SchedulerWorkMode = (typeof SCHEDULER_WORK_MODES)[number];

export function periodLabel(group: FoxessScheduleGroup): string {
  const clock = (hour: number, minute: number) =>
    `${String(hour).padStart(2, "0")}:${String(minute).padStart(2, "0")}`;
  return `${clock(group.start_hour, group.start_minute)}–${clock(group.end_hour, group.end_minute)}`;
}

export function emptySchedulerGroup(): FoxessScheduleGroup {
  return {
    start_hour: 0,
    start_minute: 0,
    end_hour: 1,
    end_minute: 0,
    work_mode: "SelfUse",
    force_power_w: 0,
    target_soc_pct: 10,
    min_soc_on_grid_pct: 10,
    max_soc_pct: 100,
    temporary: false,
  };
}

export function supportsForceSettings(group: FoxessScheduleGroup): boolean {
  return group.work_mode === "ForceCharge" || group.work_mode === "ForceDischarge";
}

export function validateSchedulerGroup(group: FoxessScheduleGroup): string | null {
  for (const [field, value, max] of [
    ["start_hour", group.start_hour, 23],
    ["end_hour", group.end_hour, 23],
    ["start_minute", group.start_minute, 59],
    ["end_minute", group.end_minute, 59],
  ] as const) {
    if (!Number.isInteger(value) || value < 0 || value > max) {
      return `${field} must be between 0 and ${max}`;
    }
  }
  if (group.start_hour * 60 + group.start_minute >= group.end_hour * 60 + group.end_minute) {
    return "start must be before end; midnight-crossing groups are not supported";
  }
  if (!(SCHEDULER_WORK_MODES as readonly string[]).includes(group.work_mode)) {
    return "work_mode must be one of SelfUse|Feedin|Backup|ForceCharge|ForceDischarge";
  }
  for (const [field, value, min, max] of [
    ["fd_pwr", group.force_power_w, 0, 30000],
    ["fd_soc", group.target_soc_pct, 10, 100],
    ["min_soc_on_grid", group.min_soc_on_grid_pct, 10, 100],
    ["max_soc", group.max_soc_pct, 10, 100],
  ] as const) {
    if (value !== null && (!Number.isFinite(value) || value < min || value > max)) {
      return `${field} must be between ${min} and ${max}`;
    }
  }
  if (
    group.min_soc_on_grid_pct !== null
    && group.max_soc_pct !== null
    && group.min_soc_on_grid_pct > group.max_soc_pct
  ) {
    return `max_soc (${group.max_soc_pct}) must be at least min_soc_on_grid (${group.min_soc_on_grid_pct})`;
  }
  if (
    group.target_soc_pct !== null
    && group.max_soc_pct !== null
    && group.target_soc_pct > group.max_soc_pct
  ) {
    return `max_soc (${group.max_soc_pct}) must be at least fd_soc (${group.target_soc_pct})`;
  }
  return null;
}
