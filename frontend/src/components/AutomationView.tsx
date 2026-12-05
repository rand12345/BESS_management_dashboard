import { useState, type ReactNode } from "react";
import { Alert, Badge, Button, Text } from "@mantine/core";
import { useMediaQuery } from "@mantine/hooks";
import type { AxleEvent, FoxessScheduleGroup, FoxessSettings, OctopusEvent, OctopusEventsResult } from "../api";
import { dayKey, eventItems, intentLine, mergeAutomation, schedulerOccurrences, shiftDay, wallTime, type AutomationItem } from "../automation";
import { bookedNoActionMessage, noActionReason, formatOctopusSlotTime } from "../octopusEvents";
import { AutomationStatus } from "./AutomationStatus";
import type { OctopusPolicy } from "../octopusPolicy";
import { siteDateTimeFormat } from "../timezone";
import { useSnapshotClock } from "../snapshotAge";
import { Pager, usePagedList } from "./ui/Pager";
import { Sheet } from "./ui/Sheet";

export type SchedulerPresentation = {
  settings?: FoxessSettings | null;
  timezone?: string;
  schedulerControls?: ReactNode;
  onEditGroup?: (group: FoxessScheduleGroup, index: number) => void;
};

export function AutomationTimeline({ items, now, timezone }: { items: AutomationItem[]; now: number; timezone: string }) {
  const today = dayKey(now, timezone);
  return <section className="automation-timeline" aria-label={`Day timeline in ${timezone}`}>
    <div className="timeline-legend"><span data-status="import">Charge / import</span><span data-status="export">Discharge / booked</span><span data-status="idle">Planned / other</span><span data-status="attention">Refused</span><span data-status="fault">Blocked</span></div>
    <div className="timeline-hours" aria-label="Hour ticks"><span>00</span><span>06</span><span>12</span><span>18</span><span>24</span></div>
    {[today, shiftDay(today, 1)].map((day) => {
      const start = wallTime(day, 0, 0, timezone);
      const end = wallTime(shiftDay(day, 1), 0, 0, timezone);
      const visible = items.filter((item) => item.start < end && item.end > start).sort((a, b) => a.start - b.start);
      const label = siteDateTimeFormat("en-GB", { timeZone: timezone, weekday: "long", day: "numeric", month: "short", year: "numeric" }).format(start);
      return <div className="timeline-day" key={day}>
        <div className="timeline-day-label">{label}<span>{end - start !== 86400000 ? `${(end - start) / 3600000}h (DST)` : ""}</span></div>
        <div className="timeline-tracks" aria-label={label}>
          {(["scheduler", "octopus", "axle"] as const).map((source) => <div className="timeline-track" key={source} aria-label={source === "octopus" ? "energy provider" : source}>
            {visible.filter((item) => item.source === source).map((item) => <span key={item.id}
              className="timeline-segment" data-status={item.status} role="img"
              aria-label={`${source}: ${item.label}, ${formatOctopusSlotTime(item.start, item.end, timezone)}${item.event ? `, ${bookingState(item.event)}` : ""}`}
              title={`${item.label} · ${formatOctopusSlotTime(item.start, item.end, timezone)}`}
              style={{ left: `${Math.max(0, (item.start - start) / (end - start)) * 100}%`,
                width: `${(Math.min(end, item.end) - Math.max(start, item.start)) / (end - start) * 100}%` }} />)}
          </div>)}
        </div>
      </div>;
    })}
  </section>;
}

export function bookingState(event: OctopusEvent): string {
  if (event.finished) return "Finished";
  if (event.provider !== "octopus") {
    return event.upstream_confirmed ? "Upstream confirmed" : "Unconfirmed";
  }
  if (event.kind === "free_electricity") return "No event booking needed";
  if (event.joined) return event.octopus_confirmed ? "Booked" : "Awaiting confirmation";
  return `Not booked · Capacity ${event.capacity_status}`;
}

export function AutomationRow({ item, timezone, dryRun, rowHeight, onEdit, onEventDetails }: {
  item: AutomationItem; timezone: string; dryRun: boolean; rowHeight: number;
  onEdit?: (group: FoxessScheduleGroup, index: number) => void;
  onEventDetails: (event: OctopusEvent) => void;
}) {
  const bookedNoAction = item.event ? bookedNoActionMessage(item.event) : null;
  const time = formatOctopusSlotTime(item.start, item.end, timezone);
  const intents = (item.refusals ?? (item.event ? [item.event] : []))
    .map((event) => intentLine(event, dryRun)).filter((line): line is string => line != null);
  const uniqueIntents = [...new Set(intents)];
  const label = item.source === "scheduler" ? item.label : item.source === "refusal" ? item.label : `${time} ${item.label}`;
  const content = <>
    <span className="automation-row-title">{label}{item.refusals && uniqueIntents.length > 0 ? ` · ${uniqueIntents.join(" · ")}` : ""}</span>
    <div className="automation-row-detail">
      {item.event && (bookedNoAction
        ? <button className="slot-chip automation-event-details" type="button" data-status="attention"
          onClick={() => onEventDetails(item.event!)}>{bookedNoAction}</button>
        : <span className="slot-chip" data-status={item.status}>{bookingState(item.event)}</span>)}
      {!item.refusals && !bookedNoAction && uniqueIntents.map((line) => <span key={line}>{line}</span>)}
      {item.event?.write_failure && <span data-status="fault">Automatic inverter action is blocked.</span>}
      <span className="muted">{siteDateTimeFormat("en-GB", { weekday: "short", day: "numeric", month: "short", timeZone: timezone }).format(item.start)}</span>
    </div>
  </>;
  return <li className="automation-row" data-source={item.source} style={{ height: rowHeight }}>
    {item.group && onEdit ? <button type="button" disabled={false} className="scheduler-line" aria-label={`Edit ${label}`}
      onClick={() => onEdit(item.group!, item.groupIndex!)}>{content}</button> : <div>{content}</div>}
  </li>;
}

export function AutomationEmpty() {
  return <p className="automation-empty">No automation items planned.</p>;
}

export function AutomationDiagnosticEntry({ event, warning, renderEvent }: {
  event?: OctopusEvent | null; warning?: string; renderEvent?: (event: OctopusEvent) => ReactNode;
}) {
  return <>
    {event && <>
      <Text component="code" size="sm">{event.code}</Text>
      {event.refusal && <Text size="sm">{event.refusal.message} ({event.refusal.code})</Text>}
      {event.write_failure && <Text size="sm">{event.write_failure}</Text>}
      {renderEvent?.(event)}
    </>}
    {warning && <Text size="sm">{warning}</Text>}
  </>;
}

export function AutomationDiagnostics({ result, renderEvent }: {
  result: OctopusEventsResult; renderEvent?: (event: OctopusEvent) => ReactNode;
}) {
  const events = result.status === "ready" ? result.events : [];
  const warnings = result.status === "ready" ? result.scheduler_wipe_warnings ?? [] : [];
  const entries = [...events.map((event) => ({ event, warning: "" })), ...warnings.map((warning) => ({ event: null, warning }))];
  const [page, setPage] = useState(0);
  const current = Math.min(page, Math.max(0, entries.length - 1));
  const entry = entries[current];
  return <div className="automation-diagnostics">
    {result.status === "upstream_error" && <Text>{result.message}</Text>}
    {result.status === "ready" && <Text size="sm">{result.money_breaker.reason ?? "No money-breaker diagnostic."}</Text>}
    <AutomationDiagnosticEntry event={entry?.event} warning={entry?.warning} renderEvent={renderEvent} />
    <Pager total={entries.length} page={current} pageSize={1} onChange={setPage} />
  </div>;
}

export function AutomationView({ result, admin, canWrite, onResetBreaker, resetError, settings = null, siteName, siteId, onPolicyChange,
  schedulerControls, onEditGroup, timezone: fallbackTimezone, axle = [], notices, renderEventDiagnostics, now: fixedNow }: SchedulerPresentation & {
  result: OctopusEventsResult; admin: boolean; canWrite: boolean;
  onResetBreaker?: () => void; resetError?: string | null; axle?: AxleEvent[];
  siteName?: string; siteId?: string; onPolicyChange?: (policy: OctopusPolicy) => Promise<void>;
  notices?: ReactNode; renderEventDiagnostics?: (event: OctopusEvent) => ReactNode; now?: number;
}) {
  const clock = useSnapshotClock(30000);
  const now = fixedNow ?? clock;
  const ready = result.status === "ready" ? result : null;
  const timezone = ready?.timezone ?? fallbackTimezone ?? "Europe/London";
  const [diagnostics, setDiagnostics] = useState(false);
  const [policyDetails, setPolicyDetails] = useState(false);
  const [selectedEvent, setSelectedEvent] = useState<OctopusEvent | null>(null);
  const items = mergeAutomation(settings, result, axle, now, timezone);
  const shortDesktop = useMediaQuery("(min-width: 768px) and (max-height: 760px)");
  const rowHeight = shortDesktop ? 80 : 88;
  const paged = usePagedList(items, rowHeight, 56);
  return <div className="automation-view">
    {!!ready?.policy_warnings?.length && <Alert color="orange" title={<>
      <span>Automation will not act on some events</span>
      <Button className="automation-policy-details-button" size="compact-sm" variant="subtle" color="orange" onClick={() => setPolicyDetails(true)} aria-haspopup="dialog">Show details</Button>
    </>} variant="light" className="automation-policy-warning" style={{ flexShrink: 0 }}>
      <ul className="automation-policy-warning-list" style={{ margin: 0, paddingLeft: "1.25rem" }}>{ready.policy_warnings.map((warning) => <li key={warning}>{warning}</li>)}</ul>
    </Alert>}
    {ready && <AutomationStatus result={ready} admin={admin} canWrite={canWrite} siteName={siteName} siteId={siteId}
      onPolicyChange={onPolicyChange} onResetBreaker={onResetBreaker} />}
    <section className="automation-settings" aria-label="Automation settings">
      <span className="muted">Times: {timezone}</span>
      {!!ready?.scheduler_wipe_warnings?.length && <Badge color="orange">Scheduler wipe warning ({ready.scheduler_wipe_warnings.length})</Badge>}
      {admin && <Button size="compact-sm" variant="subtle" onClick={() => setDiagnostics(true)}>Diagnostics</Button>}
      {resetError && <Text c="red" size="xs">{admin ? resetError : "Reset is temporarily unavailable."}</Text>}
      {result.status === "upstream_error" && <Text c="red" size="sm">Energy provider events are temporarily unavailable.</Text>}
      {ready?.policy_notices?.map((notice) => <Text key={notice} size="xs" c="dimmed" className="automation-policy-notice">{notice}</Text>)}
      {notices}
      {schedulerControls}
    </section>
    <AutomationTimeline items={[...schedulerOccurrences(settings, now, timezone), ...eventItems(result, axle)]} now={now} timezone={timezone} />
    <div className="automation-list-region" ref={paged.ref}>
      {items.length ? <ul className="automation-list" aria-label="Automation events">
        {paged.items.map((item) => <AutomationRow key={item.id} item={item} timezone={timezone}
          dryRun={ready?.dry_run ?? true} rowHeight={rowHeight} onEventDetails={setSelectedEvent}
          onEdit={canWrite ? onEditGroup : undefined} />)}
      </ul> : <AutomationEmpty />}
      <Pager total={paged.total} page={paged.page} pageSize={paged.pageSize} onChange={paged.setPage} />
    </div>
    {!!ready?.policy_warnings?.length && <Sheet opened={policyDetails} onClose={() => setPolicyDetails(false)} title="Automation will not act on some events">
      <ul className="automation-policy-details" style={{ margin: 0, paddingLeft: "1.25rem", overflowWrap: "anywhere" }}>
        {ready.policy_warnings.map((warning) => <li key={warning}>{warning}</li>)}
      </ul>
    </Sheet>}
    <Sheet opened={selectedEvent !== null} onClose={() => setSelectedEvent(null)} title="Booking details">
      {selectedEvent && <><Text fw={600}>{bookedNoActionMessage(selectedEvent)}</Text><Text>{noActionReason(selectedEvent.kind)}</Text></>}
    </Sheet>
    {admin && diagnostics && <Sheet opened={diagnostics} onClose={() => setDiagnostics(false)} title="Automation diagnostics">
      <AutomationDiagnostics result={result} renderEvent={renderEventDiagnostics} />
    </Sheet>}
  </div>;
}
