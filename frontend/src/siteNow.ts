import type { Snapshot, Telemetry } from "./types";
import type { Status } from "./theme";
import { activeFault } from "./components/InverterFaultBadge";
import { snapshotIsStale } from "./snapshotAge";

const finite = (value: number | undefined) => typeof value === "number" && Number.isFinite(value) ? value : undefined;
export function livePower(t: Telemetry = {}) {
  const x = t.extra ?? {};
  const solar = finite(t.pv_power_w);
  const inv = finite(t.inverter_power_w);
  const grid = finite(x.meterPower) ?? (finite(x.gridConsumptionPower) != null || finite(x.feedinPower) != null
    ? (finite(x.gridConsumptionPower) ?? 0) - (finite(x.feedinPower) ?? 0) : undefined);
  const battery = finite(x.batChargePower) != null || finite(x.batDischargePower) != null
    ? (finite(x.batChargePower) ?? 0) - (finite(x.batDischargePower) ?? 0)
    : finite(x.battery_power_w) != null ? x.battery_power_w / 1000
    : solar != null && inv != null ? (solar - inv) / 1000 : undefined;
  const home = finite(x.loadsPower) ?? (solar != null && grid != null
    ? Math.max(0, solar / 1000 + grid - (battery ?? 0)) : inv == null ? undefined : Math.max(0, inv / 1000));
  return { solar: solar == null ? undefined : solar / 1000, home, grid, battery, soc: finite(t.battery_soc_pct) };
}

export function nowStatus(snapshot: Snapshot | undefined, now: number, next?: string): { text: string; severity: Status } {
  const { grid, battery, soc, solar } = livePower(snapshot?.telemetry);
  const flow = grid != null && Math.abs(grid) >= 0.05 ? `${grid < 0 ? "Exporting" : "Importing"} ${Math.abs(grid).toFixed(1)} kW`
    : battery != null && Math.abs(battery) >= 0.05 ? `${battery > 0 ? "Charging" : "Discharging"} ${Math.abs(battery).toFixed(1)} kW`
    : solar != null && solar >= 0.05 ? `Generating ${solar.toFixed(1)} kW` : "Site idle";
  const stale = snapshotIsStale(snapshot, now);
  const fault = snapshot ? activeFault(snapshot.telemetry) : null;
  const alert = snapshot?.telemetry.extra?.alert_level ?? 0;
  const offline = snapshot?.online === false;
  return { text: [stale ? "Stale data" : null, fault ? `Inverter fault: ${fault}` : offline ? "Inverter offline" : alert >= 2 ? "Battery fault" : alert >= 1 ? "Battery warning" : snapshot ? flow : "Waiting for telemetry", soc == null ? null : `battery ${soc.toFixed(0)}%`, next].filter(Boolean).join(" · "),
    severity: fault || offline || alert >= 2 ? "fault" : stale || alert >= 1 ? "attention" : grid != null && grid >= 0.05 ? "import"
      : grid != null && grid <= -0.05 ? "export" : battery != null && battery >= 0.05 ? "import" : battery != null && battery <= -0.05 ? "export" : solar != null && solar >= 0.05 ? "generation" : "idle" };
}
