import { TimeSeries } from "./ui/TimeSeries";
import { Text } from "@mantine/core";
import type { HistoryResult } from "../api";
import type { Point } from "../store";

export default function PowerChart({
  data,
  history,
  timezone,
}: {
  data: Point[];
  history: HistoryResult | null;
  timezone?: string;
}) {
  if (history?.status === "not_configured") {
    return <ChartMessage>Historical telemetry is not enabled for this server.</ChartMessage>;
  }
  if (history?.status === "upstream_error") {
    return <ChartMessage>History database unavailable: {history.message}</ChartMessage>;
  }
  if (history === null) return <ChartMessage>Loading historical telemetry…</ChartMessage>;
  if (data.length === 0 || !data.some((point) => point.pv !== null || point.inv !== null || point.soc !== null))
    return (
      <ChartMessage>No readings were recorded for this range.</ChartMessage>
    );

  const d = data.map((p) => ({
    time: p.ts,
    Solar: p.pv === null ? null : +p.pv.toFixed(2),
    Inverter: p.inv === null ? null : +p.inv.toFixed(2),
    SoC: p.soc === null ? null : +p.soc.toFixed(0),
  }));

  return (
    <TimeSeries
      timezone={timezone}
      data={d}
      dataKey="time"
      withDots={false}
      connectNulls={false}
      curveType="monotone"
      yAxisLabel="kW"
      rightYAxisLabel="SoC %"
      withRightYAxis
      withLegend
      referenceLines={[{ y: 0, color: "gray.5", label: "" }]}
      series={[
        { name: "Solar", color: "var(--text-generation)" },
        { name: "Inverter", color: "blue.6" },
        { name: "SoC", color: "teal.6", yAxisId: "right" },
      ]}
    />
  );
}

function ChartMessage({ children }: { children: React.ReactNode }) {
  return (
    <Text c="dimmed" size="sm" mt="xl" ta="center">
      {children}
    </Text>
  );
}
