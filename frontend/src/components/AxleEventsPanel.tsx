import { Alert, Badge, Card, Group, Paper, Stack, Text, Title } from "@mantine/core";
import { api, type AxleEvent } from "../api";
import { useAsync } from "../hooks";
import {
  axleDirectionColor,
  axleDirectionLabel,
  axleStateLabel,
  formatAxleEventWindow,
} from "../axleEvents";
import { browserTimeZoneLabel } from "../octopusEvents";
import Loaded from "./Loaded";

function EventRow({ event }: { event: AxleEvent }) {
  return (
    <Paper withBorder p="md" radius="md" aria-label={`Axle ${axleDirectionLabel(event.direction)} event`}>
      <Stack gap="sm">
        <Group justify="space-between" align="flex-start" wrap="wrap">
          <Text size="sm" c="dimmed">
            {formatAxleEventWindow(event.start_ms, event.end_ms)}
          </Text>
          <Group gap="xs">
            <Badge color={axleDirectionColor(event.direction)} variant="light">
              {axleDirectionLabel(event.direction)}
            </Badge>
            <Badge color={event.state === "active" ? "blue" : "gray"} variant="outline">
              {axleStateLabel(event.state)}
            </Badge>
            {event.opted_out && <Badge color="gray" variant="light">Opted out</Badge>}
          </Group>
        </Group>
      </Stack>
    </Paper>
  );
}

export default function AxleEventsPanel({ siteId }: { siteId: string }) {
  const state = useAsync(() => api.axleEvents(siteId), [siteId], siteId);

  return (
    <Loaded state={state}>
      {(result) => {
        if (!result.configured) return null;
        return (
          <Card withBorder aria-label="Axle VPP upcoming events">
            <Group justify="space-between" align="baseline" mb="sm">
              <Title order={4}>Axle VPP upcoming events</Title>
              <Text size="xs" c="dimmed">Times in {browserTimeZoneLabel()}</Text>
            </Group>
            <Stack gap="sm">
              <Text size="sm">
                Axle applies this event to the inverter directly. The dashboard only reports it — it
                does not create or remove scheduler entries for Axle events.
              </Text>
              {result.error ? (
                <Alert color="red" title="Axle event data unavailable" variant="light" aria-label="Axle event data unavailable">
                  {result.error}
                </Alert>
              ) : result.events.length === 0 ? (
                <Text c="dimmed">No upcoming Axle events.</Text>
              ) : (
                result.events.map((event) => <EventRow key={`${event.start_ms}-${event.end_ms}`} event={event} />)
              )}
            </Stack>
          </Card>
        );
      }}
    </Loaded>
  );
}
