import type { CostReport } from "../costReport";
import { Kpi } from "./ui/Kpi";
import "./costPerformance.css";

const pounds = (p: number) => (p / 100).toLocaleString("en-GB", { style: "currency", currency: "GBP" });
const percent = (v: number) => `${v.toFixed(1)} %`;
const kwh = (v: number) => `${v.toLocaleString("en-GB", { minimumFractionDigits: 1, maximumFractionDigits: 1 })} kWh`;

export function CostPerformance({ cost: c }: { cost: CostReport }) {
  const money = c.connected && c.saving_p != null;
  return <section className="cost-performance" aria-label="Cost performance">
    <h2>Cost performance</h2>
    <div className="cost-kpis">
      {money ? <>
        <Kpi label="Saved" value={pounds(c.saving_p!)} delta={`${percent(c.saving_pct ?? 0)} of baseline`} />
        <Kpi label="Solar / battery / Happy Hours" value={`${pounds(c.solar_value_p ?? 0)} / ${pounds(c.battery_value_p ?? 0)} / ${pounds(c.happy_hour_value_p ?? 0)}`} />
        <Kpi label="Average / peak" value={`${c.average_p == null ? "—" : `${c.average_p.toFixed(1)}p`} / ${c.peak_rate == null ? "—" : `${c.peak_rate.toFixed(1)}p`}`} unit="/ kWh" />
      </> : <>
        <Kpi label="Battery share of peak use" value={percent(c.battery_peak_share)} delta={kwh(c.battery_peak_kwh)} />
        <Kpi label="Solar used at home" value={c.pv > 0 ? kwh(c.solar_used) : "None recorded"} />
      </>}
      <Kpi label={c.connected ? "Bought off-peak or free" : "Bought off-peak / peak"}
        value={c.connected ? percent(c.offpeak_share) : `${percent(c.offpeak_share)} / ${percent(c.imp === 0 ? 0 : 100 - c.offpeak_share)}`} />
    </div>
    <p className="muted cost-provenance">{c.connected
      ? money ? `Costs from Octopus smart-meter data (${Math.round(c.coverage.meter / Math.max(1, c.coverage.present) * 100)} %) and inverter readings; standing charge excluded`
        : "Tariff data incomplete; costs unavailable."
      : `Off-peak ${c.offpeak_window} ${c.assumed ? "assumed" : "configured"}; tariff not connected, costs not shown.`}
      {c.coverage.present < c.coverage.expected && ` · ${c.coverage.present} of ${c.coverage.expected} half-hours recorded`}
    </p>
  </section>;
}
