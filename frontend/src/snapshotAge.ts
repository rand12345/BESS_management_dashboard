import { useEffect, useState } from "react";
import type { Snapshot } from "./types";

export const STALE_SNAPSHOT_MS = 150_000;

export function snapshotAgeMs(snapshot: Pick<Snapshot, "ts">, now = Date.now()): number {
  return Math.max(0, now - snapshot.ts);
}

export function snapshotIsStale(snapshot: Pick<Snapshot, "ts"> | undefined, now = Date.now()): boolean {
  return !snapshot || snapshotAgeMs(snapshot, now) > STALE_SNAPSHOT_MS;
}

function compactAge(ageMs: number): string {
  const seconds = Math.floor(ageMs / 1_000);
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  return `${Math.floor(minutes / 60)}h`;
}

export function snapshotAgeLabel(snapshot: Pick<Snapshot, "ts"> | undefined, now = Date.now()): string {
  if (!snapshot) return "no updates yet";
  const age = snapshotAgeMs(snapshot, now);
  return age > STALE_SNAPSHOT_MS
    ? `no update in ${compactAge(age)}`
    : `updated ${compactAge(age)} ago`;
}

/** Browser clock refreshed often enough for compact second-level age labels. */
export function useSnapshotClock(intervalMs = 5_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), intervalMs);
    return () => window.clearInterval(timer);
  }, [intervalMs]);
  return now;
}
