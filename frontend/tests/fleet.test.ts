import { describe, expect, it } from "vitest";
import { compareFleetRows, fleetInverterPower, fleetPower, fleetReading, type FleetSortKey } from "../src/fleet";
import { STALE_SNAPSHOT_MS } from "../src/snapshotAge";
import type { Site, Snapshot, Telemetry } from "../src/types";

const now = 1_800_000_000_000;
const inverter = { id: "converter", name: "Converter", manufacturer: "Example", model: "Sample",
  has_source: true, control_supported: false, batteries: [] };
const site: Site = { id: "field", name: "Field", inverters: [
  { ...inverter, batteries: [{ id: "reserve", name: "Reserve", manufacturer: "Example", model: "Sample" }] },
  { ...inverter, id: "placeholder", has_source: false },
] };

function sample(telemetry: Telemetry, overrides: Partial<Snapshot> = {}): Snapshot {
  return { site: site.id, inverter: inverter.id, ts: now, online: true, telemetry, ...overrides };
}

describe("fleet readings", () => {
  it("aggregates source-backed readings, preserving signs, zero and missing values", () => {
    const reading = fleetReading(site, {
      "field/converter": sample({ pv_power_w: 2200, inverter_power_w: -1800, battery_soc_pct: 40, extra: { meterPower: 1.5 } }),
      "field/converter/reserve": sample({ inverter_power_w: 600, battery_soc_pct: 80, extra: { battery_power_w: -250 } }, { battery: "reserve" }),
      "field/placeholder": sample({ pv_power_w: 10_000 }),
    }, now);
    expect(reading).toMatchObject({ solar: 2.2, grid: 1.5, battery: 3.75, soc: 60, socs: [40, 80], total: 2, online: 2, status: "online" });
    expect(reading.inverter).toBeCloseTo(-1.2);
    const partial = fleetReading(site, { "field/converter": sample({ inverter_power_w: 0, pv_power_w: 0 }),
      "field/converter/reserve": sample({ inverter_power_w: Infinity }) }, now);
    expect(partial).toMatchObject({ solar: 0, inverter: 0, soc: undefined, grid: undefined });
  });

  it("counts fresh online units and lets faults take precedence over stale readings", () => {
    expect(fleetReading(site, {}, now)).toMatchObject({ status: "stale", online: 0, inverter: undefined });
    const fresh = sample({}, { ts: now - STALE_SNAPSHOT_MS });
    const stale = sample({}, { ts: fresh.ts - 1 });
    const latest = { "field/converter": fresh, "field/converter/reserve": stale };
    expect(fleetReading(site, latest, now)).toMatchObject({ status: "stale", online: 1 });
    for (const fault of [
      { ...stale, online: false },
      { ...stale, telemetry: { status: { currentFault: "Over temperature" } } },
      { ...stale, telemetry: { extra: { alert_level: 2 } } },
    ]) {
      expect(fleetReading(site, { ...latest, "field/converter/reserve": fault }, now))
        .toMatchObject({ status: "fault", online: 1 });
    }
  });

  it("formats inverter net power with its sign and keeps absent power distinct from zero", () => {
    expect(fleetInverterPower(-0.828)).toBe("-0.8 kW");
    expect(fleetInverterPower(1.69)).toBe("1.7 kW");
    expect(fleetInverterPower(0)).toBe("0.0 kW");
    expect(fleetInverterPower(undefined)).toBe("—");
    expect(fleetPower(-0.828)).toBe("0.8 kW");
  });
});

describe("fleet sort keys", () => {
  const readings = [
    { name: "Cedar", solar: 4, inverter: -2, grid: 1, soc: 40 },
    { name: "Birch", solar: 1, inverter: 0, grid: -2, soc: 80 },
    { name: "Alder", solar: 2, inverter: 5, grid: 0, soc: 20 },
  ].map(({ name, ...values }) => ({ ...fleetReading({ ...site, name }, {}, now), ...values }));

  it.each<[FleetSortKey, string[]]>([
    ["name", ["Alder", "Birch", "Cedar"]],
    ["solar", ["Birch", "Alder", "Cedar"]],
    ["inverter", ["Cedar", "Birch", "Alder"]],
    ["grid", ["Birch", "Alder", "Cedar"]],
    ["soc", ["Alder", "Cedar", "Birch"]],
  ])("orders rows by %s in both directions", (sort, expected) => {
    const sortedNames = (direction: number) => [...readings]
      .sort((a, b) => direction * compareFleetRows(a, b, sort)).map((row) => row.site.name);
    expect(sortedNames(1)).toEqual(expected);
    expect(sortedNames(-1)).toEqual([...expected].reverse());
  });

  it("sorts missing numeric values below known values and ties missing values", () => {
    const missing = { ...readings[0], inverter: undefined };
    expect(compareFleetRows(missing, readings[0], "inverter")).toBeLessThan(0);
    expect(compareFleetRows(missing, missing, "inverter")).toBe(0);
  });
});
