import { describe, expect, it } from "vitest";
import { fmtNum } from "../src/format";
import { formatStatistic, hasRecordedValue, historyToLivePoints, historyWindowSeconds, liveBufferCapacity, mergeLivePoints } from "../src/history";
import { formatRoute, parseRoute, routeScope } from "../src/route";
import { emptySchedulerGroup, periodLabel, schedulerNumberInputValue, schedulerOptionalNumber, validateSchedulerGroup } from "../src/scheduler";
import { snapshotAgeLabel, snapshotAgeMs, STALE_SNAPSHOT_MS } from "../src/snapshotAge";
import { lockSwipeAxis, swipeResult, swipeStartAllowed } from "../src/swipeMath";
import { parseTimeExpr, rangeLabel, resolveRange, zoomOut } from "../src/timeRange";

describe("formatting", () => {
  it("groups digits, preserves sign and pads to the requested precision", () => {
    expect(fmtNum(13435)).toBe("13,435");
    expect(fmtNum(-13435.1, 2)).toBe("-13,435.10");
    expect(formatStatistic(0, "battery_soc_pct", 3)).toBe("0.0 %");
    expect(formatStatistic(0, "battery_soc_pct", 0)).toBe("not recorded");
    expect(formatStatistic(null, "battery_soc_pct", 3)).toBe("not recorded");
    expect(formatStatistic(1, "custom", 1)).toBe("1.00");
  });

  it("clamps future ages, then changes to a stale label after the threshold", () => {
    expect(snapshotAgeMs({ ts: 1001 }, 1000)).toBe(0);
    expect(snapshotAgeLabel(undefined, 0)).toBe("no updates yet");
    expect(snapshotAgeLabel({ ts: 0 }, STALE_SNAPSHOT_MS)).toBe("updated 2m ago");
    expect(snapshotAgeLabel({ ts: 0 }, STALE_SNAPSHOT_MS + 1)).toBe("no update in 2m");
  });
});

describe("history and time ranges", () => {
  it("converts watts to kW, preserves gaps and uses the latest duplicate sample", () => {
    const persisted = historyToLivePoints([{ t: 20, v: [1400, -900, 75] }, { t: 10, v: [null, 0] }]);
    expect(persisted).toEqual([{ ts: 20, pv: 1.4, inv: -0.9, soc: 75 }, { ts: 10, pv: null, inv: 0, soc: null }]);
    const live = { ts: 20, pv: 2, inv: null, soc: 76 };
    expect(mergeLivePoints(persisted, [live], 1)).toEqual([live]);
    expect(mergeLivePoints(persisted, [live], 3).map(({ ts }) => ts)).toEqual([10, 20]);
    expect(hasRecordedValue([{ t: 10, v: [null, 0] }], 0)).toBe(false);
    expect(hasRecordedValue([{ t: 10, v: [null, 0] }], 1)).toBe(true);
    expect(historyWindowSeconds(0, 31 * 86400000)).toBe(3720);
    expect(liveBufferCapacity(3_600_000, 60_000)).toBe(61);
  });

  it("resolves relative and rounded ranges against one clock and rejects invalid input", () => {
    const now = new Date(2026, 4, 12, 15, 20).getTime();
    const span = { kind: "relative", from: "now-6h", to: "now" } as const;
    expect(rangeLabel(span)).toBe("Last 6 hours");
    expect(resolveRange(span, now)).toEqual({ from: now - 6 * 3600000, to: now });
    expect(parseTimeExpr("now/d", now)).toBe(new Date(2026, 4, 12).getTime());
    expect(zoomOut(span, now)).toEqual({ kind: "absolute", from: now - 9 * 3600000, to: now + 3 * 3600000 });
    expect(() => parseTimeExpr("now-5h\n", now)).toThrow();
    expect(() => resolveRange({ kind: "absolute", from: 10, to: 10 })).toThrow(/earlier/);
  });
});

it("keeps a scoped identity on permitted views and preserves independent URL arguments", () => {
  const scope = routeScope({ role: "read_only", sites: ["field", "field"], email: null, ingress: "other" }, []);
  expect(scope).toEqual({ sites: ["field"], fleet: false, admin: false });
  expect(parseRoute("?view=fleet", scope)).toEqual({ view: "site", site: "field", tab: "now" });
  expect(parseRoute("?view=admin", scope)).toEqual({ view: "not-found" });
  expect(parseRoute("?site=orchard&tab=octopus", scope)).toEqual({ view: "not-found" });
  const admin = { ...scope, admin: true };
  const route = parseRoute("?view=admin&section=sources&site=ignored&inverter=sample", admin);
  expect(route).toEqual({ view: "admin", section: "sources", inverter: "sample" });
  expect(formatRoute(route, "?site=old&from=now-6h")).toBe("/?from=now-6h&view=admin&section=sources&inverter=sample");
});

it("validates scheduler times, mode and state-of-charge limits without coercing draft blanks", () => {
  const group = emptySchedulerGroup();
  expect(periodLabel(group)).toBe("00:00–01:00");
  expect(validateSchedulerGroup(group)).toBeNull();
  expect(validateSchedulerGroup({ ...group, end_minute: 60 })).toMatch(/end_minute/);
  expect(validateSchedulerGroup({ ...group, start_hour: 23 })).toMatch(/midnight/);
  expect(validateSchedulerGroup({ ...group, work_mode: "invalid" })).toMatch(/work_mode/);
  expect(validateSchedulerGroup({ ...group, force_power_w: Infinity })).toMatch(/fd_pwr/);
  expect(validateSchedulerGroup({ ...group, min_soc_on_grid_pct: 70, max_soc_pct: 60 })).toMatch(/min_soc_on_grid/);
  expect(validateSchedulerGroup({ ...group, target_soc_pct: 90, max_soc_pct: 80 })).toMatch(/fd_soc/);
  expect(schedulerNumberInputValue("")).toBeNull();
  expect(schedulerOptionalNumber("0")).toBe(0);
});

it("locks swipe direction, applies velocity and distance thresholds, and never wraps tabs", () => {
  expect(swipeStartAllowed(19, 390)).toBe(false);
  expect(swipeStartAllowed(20, 390)).toBe(true);
  expect(lockSwipeAxis("pending", 5, 4)).toBe("pending");
  expect(lockSwipeAxis("pending", 20, 19)).toBe("vertical");
  expect(lockSwipeAxis("vertical", 100, 0)).toBe("vertical");
  const swipe = { axis: "horizontal", dx: -35, dy: 5, index: 0, count: 3, width: 390 } as const;
  expect(swipeResult({ ...swipe, elapsed: 60 }).next).toBe(1);
  expect(swipeResult({ ...swipe, elapsed: 250 }).next).toBe(0);
  expect(swipeResult({ ...swipe, index: 2, dx: -160, elapsed: 60, reducedMotion: true }))
    .toEqual({ next: 2, translation: 0, duration: 0 });
});
