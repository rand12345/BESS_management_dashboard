import { LineChart, type LineChartProps } from "@mantine/charts";
import { roundTicks, timeLabel } from "./chartMath";
import { siteDateTimeFormat } from "../../timezone";

type Props = Omit<LineChartProps, "h" | "dataKey"> & { timezone?: string; dataKey?: string };

/** The parent assigns height; both axes and tooltip share the site's clock. */
export function TimeSeries({ timezone, dataKey = "time", data, series, ...props }: Props) {
  const timestamps = data.map((row) => Number(row[dataKey])).filter(Number.isFinite);
  const from = timestamps.length ? Math.min(...timestamps) : 0;
  const to = timestamps.length ? Math.max(...timestamps) : 0;
  const axis = (right: boolean) => {
    const values = data.flatMap((row) => series.filter((s) => (s.yAxisId === "right") === right)
      .map((s) => row[s.name]).filter((v): v is number => typeof v === "number" && Number.isFinite(v)));
    const ticks = roundTicks(Math.min(...values), Math.max(...values));
    return { ticks, domain: [ticks[0], ticks[ticks.length - 1]], tickFormatter: (v: number) => String(v) };
  };
  const label = (value: number) => timeLabel(Number(value), from, to, timezone);
  return <div className="time-series" data-no-swipe>
    <LineChart {...props} h="100%" data={data} dataKey={dataKey} series={series}
      withDots={false} connectNulls={false} textColor="var(--text-muted)"
      yAxisProps={axis(false)} rightYAxisProps={axis(true)}
      xAxisProps={{ tickFormatter: label, minTickGap: 32 }}
      tooltipProps={{ content: ({ active, label: timestamp, payload }) => {
        if (!active || !payload?.length) return null;
        const sameDay = siteDateTimeFormat("en-GB", { timeZone: timezone, dateStyle: "short" });
        const date = from && sameDay.format(from) !== sameDay.format(to)
          ? siteDateTimeFormat("en-GB", { timeZone: timezone, weekday: "short", day: "numeric", month: "short" }).format(Number(timestamp)) + ", " : "";
        const time = siteDateTimeFormat("en-GB", { timeZone: timezone, hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(Number(timestamp));
        return <div className="chart-tooltip" role="status"><strong>{date}{time}</strong>
          {payload.filter((entry) => typeof entry.value === "number").map((entry) => {
            const item = series.find((s) => s.name === entry.dataKey);
            const unit = item?.yAxisId === "right" ? props.rightYAxisLabel : props.yAxisLabel;
            return <div key={String(entry.dataKey)}>{item?.label ?? entry.name}: {Number(entry.value).toLocaleString("en-GB", { maximumFractionDigits: 2 })}{unit ? ` ${unit}` : ""}</div>;
          })}</div>;
      } }} />
  </div>;
}
