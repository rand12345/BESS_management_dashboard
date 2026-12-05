import { useEffect, useState } from "react";
import { Alert, Badge, Group, Stack, Text } from "@mantine/core";
import { api, type OctopusEvent, type OctopusScheduleIntent } from "../api";
import { useAsync } from "../hooks";
import { useStore, canWriteSite, isAdmin } from "../store";
import {
  formatScheduleWindow,
  formatWatts,
  noActionReason,
  bookedNoActionMessage,
  workModeLabel,
} from "../octopusEvents";
import { AutomationView, type SchedulerPresentation } from "./AutomationView";
import { AutomationSourceNotice } from "./AutomationSourceNotice";
import { putOctopusPolicy, type OctopusPolicy } from "../octopusPolicy";
import type { OctopusEventsResult } from "../api";

function PlannedAction({ event }: { event: OctopusEvent }) {
  if (event.finished) {
    return (
      <Alert color="gray" title="Finished event" variant="light">
        This is the most recent completed event, retained for context. No inverter action will be taken.
      </Alert>
    );
  }
  if (
    event.kind === "weekend_happy_hour" &&
    !event.joined &&
    event.capacity_status === "full"
  ) {
    return (
      <Alert color="gray" title="Happy Hour fully booked" variant="light">
        This event will not be booked and no inverter schedule will be written.
      </Alert>
    );
  }
  if (event.kind === "weekend_happy_hour" && (!event.joined || !event.octopus_confirmed)) {
    return (
      <Alert color="gray" title={event.joined ? "Awaiting Octopus confirmation" : "No confirmed booking"} variant="light">
        Charging requires a current booking confirmed by Octopus. If a confirmed booking is
        cancelled, its automation charge group is removed automatically.
      </Alert>
    );
  }
  if (event.intent_error) {
    return (
      <Alert color="red" title="No safe schedule can be produced" variant="light">
        {event.intent_error}
      </Alert>
    );
  }
  if (!event.intended_action) {
    return (
      <Alert color="red" title="Intended action unavailable" variant="light">
        The backend did not return an intended action for this event.
      </Alert>
    );
  }
  if (event.intended_action.type === "no_action") {
    return (
      <Stack gap={4}>
        {bookedNoActionMessage(event)
          ? <Alert color="orange" variant="light">{bookedNoActionMessage(event)}</Alert>
          : <Badge color="gray" variant="light">No inverter change</Badge>}
        <Text size="sm">{noActionReason(event.intended_action.kind)}</Text>
      </Stack>
    );
  }
  return <ScheduleGroup group={event.intended_action} />;
}

function ScheduleGroup({
  group,
}: {
  group: Extract<OctopusScheduleIntent, { type: "group" }>;
}) {
  return (
    <Stack gap={4}>
      <Group gap="xs">
        <Badge color="orange" variant="light">Same-day temporary scheduler group</Badge>
        <Badge color="energy" variant="outline">{workModeLabel(group.work_mode)}</Badge>
      </Group>
      <Text size="sm">
        {formatScheduleWindow(group)} inverter local time
        {group.fd_pwr == null ? "" : ` · ${formatWatts(group.fd_pwr)}`}
        {group.fd_soc == null ? "" : ` · target SoC ${group.fd_soc}%`}
      </Text>
      <Text size="xs" c="dimmed">
        This temporary group is removed after the event.
      </Text>
    </Stack>
  );
}

export default function OctopusEventsPanel(props: { siteId: string } & SchedulerPresentation) {
  return <SiteOctopusEvents key={props.siteId} {...props} />;
}

function SiteOctopusEvents({ siteId, ...presentation }: { siteId: string } & SchedulerPresentation) {
  const me = useStore((s) => s.me);
  const canWrite = canWriteSite(me, siteId);
  const admin = isAdmin(me);
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => setRefresh((value) => value + 1), 30_000);
    return () => window.clearInterval(timer);
  }, [siteId]);
  const state = useAsync(() => api.octopusEvents(siteId), [siteId, refresh], siteId);
  const axle = useAsync(() => api.axleEvents(siteId), [siteId, refresh], siteId);
  const [resetError, setResetError] = useState<string | null>(null);
  const [policyResult, setPolicyResult] = useState<OctopusEventsResult | null>(null);
  const siteName = useStore((s) => s.sites.find((site) => site.id === siteId)?.name ?? siteId);
  useEffect(() => setPolicyResult(null), [state.data]);
  async function changePolicy(policy: OctopusPolicy) {
    await putOctopusPolicy(siteId, policy);
    const fresh = await api.octopusEvents(siteId);
    if (fresh.status !== "ready") throw new Error("Policy saved; could not refresh Octopus events. Refresh to check the server state.");
    setPolicyResult(fresh);
    setRefresh((value) => value + 1);
  }

  async function resetBreaker() {
    if (!window.confirm("Re-arm the money breaker? This permits only future legitimate same-day automation writes.")) return;
    try {
      setResetError(null);
      await api.resetMoneyBreaker(siteId);
      setRefresh((value) => value + 1);
    } catch (error) {
      setResetError(String(error));
    }
  }

  return <OctopusEventsView result={policyResult ?? state.data ?? { status: "not_configured" }} admin={admin} canWrite={canWrite}
    siteName={siteName} siteId={siteId} onPolicyChange={admin ? changePolicy : undefined}
    {...presentation} axle={axle.data?.events ?? []} onResetBreaker={resetBreaker} resetError={resetError}
    notices={<><AutomationSourceNotice state={state} role={me?.role} message="Energy provider events are temporarily unavailable." />
      <AutomationSourceNotice state={axle} role={me?.role} message="Axle events are temporarily unavailable." />
      {axle.data?.error && <Text size="xs" c="red">Axle events are temporarily unavailable.</Text>}</>} />;
}

export function OctopusEventsView(props: React.ComponentProps<typeof AutomationView>) {
  return <AutomationView {...props} renderEventDiagnostics={(event) => <PlannedAction event={event} />} />;
}
