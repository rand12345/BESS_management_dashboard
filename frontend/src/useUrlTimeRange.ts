import { useEffect, useState } from "react";
import { resolveRange, type TimeRange } from "./timeRange";

/** Invalid/mixed URL bounds leave the supplied default intact. */
export function readUrlTimeRange(search: string, fallback: TimeRange, now: number): TimeRange {
  try {
    const params = new URLSearchParams(search);
    const from = params.get("from");
    const to = params.get("to");
    if (!from?.trim() || !to?.trim()) return fallback;
    const range: TimeRange = from.startsWith("now") && to.startsWith("now")
      ? { kind: "relative", from, to }
      : { kind: "absolute", from: Number(from), to: Number(to) };
    resolveRange(range, now);
    return range;
  } catch {
    return fallback;
  }
}

export function useUrlTimeRange(fallback: TimeRange) {
  const [range, setRange] = useState<TimeRange>(() =>
    readUrlTimeRange(window.location.search, fallback, Date.now()),
  );
  useEffect(() => {
    const restore = () => setRange(readUrlTimeRange(window.location.search, fallback, Date.now()));
    window.addEventListener("popstate", restore);
    return () => window.removeEventListener("popstate", restore);
    // The fallback is the initial default, not a navigation dependency.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useEffect(() => {
    try {
      const url = new URL(window.location.href);
      url.searchParams.set("from", String(range.from));
      url.searchParams.set("to", String(range.to));
      window.history.replaceState(window.history.state, "", url);
    } catch {
      // URL sync must never prevent the history view from working.
    }
  }, [range]);
  return [range, setRange] as const;
}
