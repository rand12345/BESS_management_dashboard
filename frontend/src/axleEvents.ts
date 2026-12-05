import type { AxleDirection, AxleEventState } from "./api";
import { formatOctopusEventWindow } from "./octopusEvents";

export function formatAxleEventWindow(startMs: number, endMs: number): string {
  return formatOctopusEventWindow(startMs, endMs);
}

export function axleDirectionLabel(direction: AxleDirection): string {
  return direction === "export" ? "Export · discharge" : "Import · charge";
}

export function axleDirectionColor(direction: AxleDirection): string {
  return direction === "export" ? "orange" : "teal";
}

export function axleStateLabel(state: AxleEventState): string {
  return state === "active" ? "Active" : state === "upcoming" ? "Upcoming" : "Ended";
}
