import { Badge, Group, SimpleGrid, Stack, Text, Tooltip } from "@mantine/core";
import type { Telemetry } from "../types";

const ALERT = [
  { label: "OK", color: "teal" },
  { label: "Warning", color: "yellow" },
  { label: "Fault", color: "red" },
];

/** Standardised alert level (0 ok · 1 warning · 2 fault) → badge meta. */
export function alertOf(t?: Telemetry) {
  const lvl = Math.min(2, Math.max(0, Math.round(t?.extra?.alert_level ?? 0)));
  return { lvl, ...ALERT[lvl] };
}

/** A device is a battery/BMS if it reports standardised pack metrics. */
export function isBattery(t?: Telemetry) {
  const e = t?.extra;
  return !!e && ("cell_mv_min" in e || "battery_power_w" in e);
}

/** Seconds → compact "Xd Yh" / "Xh Ym" / "Ym" uptime string. */
function fmtUptime(s: number) {
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  return `${m}m`;
}

/** Compact, manufacturer-agnostic BMS readout from the standardised fields. */
export default function BatteryDetail({ t, compact }: { t: Telemetry; compact?: boolean }) {
  const e = t.extra ?? {};
  const has = (k: string) => e[k] !== undefined;
  const delta = has("cell_mv_min") && has("cell_mv_max") ? e.cell_mv_max - e.cell_mv_min : undefined;

  const items: { label: string; value: string; hint?: string }[] = [];
  if (has("cell_mv_min") && has("cell_mv_max"))
    items.push({
      label: "Cell voltage",
      value: `${e.cell_mv_min.toFixed(0)}–${e.cell_mv_max.toFixed(0)} mV`,
      hint: delta !== undefined ? `spread Δ${delta.toFixed(0)} mV` : undefined,
    });
  if (has("temp_min_c") && has("temp_max_c"))
    items.push({ label: "Temperature", value: `${e.temp_min_c.toFixed(1)}–${e.temp_max_c.toFixed(1)} °C` });
  if (has("balancing_cells"))
    items.push({ label: "Balancing", value: `${e.balancing_cells.toFixed(0)} cell${e.balancing_cells === 1 ? "" : "s"}` });
  if (has("pack_volts")) items.push({ label: "Pack voltage", value: `${e.pack_volts.toFixed(1)} V` });
  if (has("state_of_health")) items.push({ label: "State of health", value: `${e.state_of_health.toFixed(0)} %` });
  // Hardware / WiFi / MQTT uptime (BMS health & link stability) — full view only.
  if (!compact && has("hw_uptime_s"))
    items.push({ label: "Hardware up", value: fmtUptime(e.hw_uptime_s), hint: `${Math.round(e.hw_uptime_s)} s` });
  if (!compact && has("wifi_uptime_s"))
    items.push({ label: "WiFi up", value: fmtUptime(e.wifi_uptime_s), hint: `${Math.round(e.wifi_uptime_s)} s` });
  if (!compact && has("mqtt_uptime_s"))
    items.push({ label: "MQTT up", value: fmtUptime(e.mqtt_uptime_s), hint: `${Math.round(e.mqtt_uptime_s)} s` });

  return (
    <SimpleGrid cols={compact ? 2 : 3} spacing={compact ? 6 : "sm"} verticalSpacing={compact ? 4 : "xs"}>
      {items.map((it) => (
        <Stack key={it.label} gap={0}>
          <Text size="10px" c="dimmed" tt="uppercase">
            {it.label}
          </Text>
          <Tooltip label={it.hint} disabled={!it.hint} withArrow>
            <Text size={compact ? "sm" : "md"} fw={600} w="fit-content">
              {it.value}
            </Text>
          </Tooltip>
        </Stack>
      ))}
    </SimpleGrid>
  );
}

/** Battery charge/discharge power, signed (+ charging · − discharging). */
export function BatteryPower({ t }: { t: Telemetry }) {
  const w = t.extra?.battery_power_w ?? 0;
  const charging = w >= 0;
  return (
    <Stack gap={2}>
      <Tooltip
        multiline
        w={220}
        label="Battery power. Positive = charging the pack. Negative = discharging to load."
        withArrow
      >
        <Group gap={6}>
          <Text size="xs" c="dimmed" style={{ borderBottom: "1px dotted var(--mantine-color-dimmed)" }}>
            Battery
          </Text>
        </Group>
      </Tooltip>
      <Text fw={700} size="lg" c={charging ? "teal" : "blue"}>
        {(w / 1000).toFixed(2)} kW
      </Text>
      <Text size="xs" c="dimmed">
        {w === 0 ? "idle" : charging ? "charging" : "discharging"}
      </Text>
    </Stack>
  );
}

/** Alert badge; renders nothing when OK so cards stay clean. */
export function AlertBadge({ t }: { t?: Telemetry }) {
  const a = alertOf(t);
  if (a.lvl === 0) return null;
  return (
    <Badge color={a.color} variant="filled">
      {a.label}
    </Badge>
  );
}
