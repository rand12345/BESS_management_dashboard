import { TimeSeries } from "./ui/TimeSeries";
import { Text } from "@mantine/core";
import type { HistoryResult } from "../api";
import { hasRecordedValue } from "../history";

export default function GridChart({ history, timezone }: { history: HistoryResult | null; timezone?: string }) {
  let message: string | null = null;
  if (history === null) message = "Loading historical telemetry…";
  else if (history.status === "not_configured") message = "Historical telemetry is not enabled for this server.";
  else if (history.status === "upstream_error") message = `History database unavailable: ${history.message}`;
  else if (!hasRecordedValue(history.points, 0) && !hasRecordedValue(history.points, 1)) {
    message = "No readings were recorded for this range.";
  }

  if (message !== null || history?.status !== "ready") {
    return <Text c="dimmed" size="sm" mt="xl" ta="center">{message}</Text>;
  }

  return (
    <TimeSeries
      timezone={timezone}
      data={history.points.map((point) => ({
        time: point.t,
        // FoxESS extras already use kW; retain the import/export sign.
        "Grid power (kW)": point.v[0] ?? null,
        "Voltage (V)": point.v[1] ?? null,
      }))}
      dataKey="time"
      withDots={false}
      connectNulls={false}
      curveType="monotone"
      yAxisLabel="kW"
      rightYAxisLabel="V"
      // Mains sits near 240 V; a zero-based axis would flatten it.
      withRightYAxis
      withLegend
      referenceLines={[{ y: 0, color: "gray.5", label: "" }]}
      series={[
        { name: "Grid power (kW)", color: "blue.6" },
        { name: "Voltage (V)", color: "orange.6", yAxisId: "right" },
      ]}
    />
  );
}
