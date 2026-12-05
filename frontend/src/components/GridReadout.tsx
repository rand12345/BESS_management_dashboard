import { Group, Stack, Text } from "@mantine/core";
import type { Telemetry } from "../types";

function finiteValue(value: number | undefined): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

export default function GridReadout({ t }: { t?: Telemetry }) {
  const voltage = finiteValue(t?.extra?.RVolt);
  const power = finiteValue(t?.extra?.meterPower);
  const frequency = finiteValue(t?.extra?.RFreq);

  return (
    <Group justify="space-between" align="flex-start" gap="md">
      <Stack gap={2}>
        <Text size="xs" c="dimmed">Grid voltage</Text>
        <Text fw={600} size="sm">{voltage === undefined ? "—" : `${voltage.toFixed(1)} V`}</Text>
      </Stack>
      <Stack gap={2}>
        <Text size="xs" c="dimmed">Grid power</Text>
        <Text fw={600} size="sm" c={power === undefined ? undefined : power < 0 ? "teal" : "blue"}>
          {power === undefined ? "—" : `${power < 0 ? "Exporting" : "Importing"} ${Math.abs(power).toFixed(2)} kW`}
        </Text>
      </Stack>
      <Stack gap={2}>
        <Text size="xs" c="dimmed">Frequency</Text>
        <Text fw={600} size="sm">{frequency === undefined ? "—" : `${frequency.toFixed(2)} Hz`}</Text>
      </Stack>
    </Group>
  );
}
