import { Button } from "@mantine/core";
import { IconCalendarCheck, IconPlug, IconShieldCheck, IconTicket } from "@tabler/icons-react";
import type { OctopusEventsResult } from "../api";
import type { OctopusPolicy } from "../octopusPolicy";
import { siteDateTimeFormat } from "../timezone";

export function AutomationStatus({ result, admin, canWrite, siteId, onResetBreaker }: {
  result: Extract<OctopusEventsResult, { status: "ready" }>;
  admin: boolean; canWrite: boolean; siteName?: string; siteId?: string;
  onPolicyChange?: (policy: OctopusPolicy) => Promise<void>; onResetBreaker?: () => void;
}) {
  const time = (stamp: number) => siteDateTimeFormat("en-GB", { timeZone: result.timezone,
    hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(stamp);
  const breaker = result.money_breaker;
  const protection = breaker.tripped
    ? `Tripped${breaker.tripped_at_ms == null ? " · time unavailable" : ` at ${time(breaker.tripped_at_ms)}`}`
    : breaker.armed ? "Armed" : "Off";
  const protectionStatus = breaker.tripped ? "fault" : breaker.armed ? "generation" : "idle";
  const control = !result.control_supported ? "Unavailable" : result.dry_run ? "Dry run (Off)" : "Live";
  const octopus = result.provider === "octopus";
  return <>
    <div className="automation-status-grid">
      <section className="automation-status-tile" aria-label={`${octopus ? "Octopus auto-booking" : "Provider auto-join"}: ${result.auto_join ? "on" : "off"}`}>
        <span className="tile-label"><IconCalendarCheck aria-hidden="true" size={16} />{octopus ? "Auto-booking" : "Auto-join"}</span>
        <div><span className="state-pill" data-status={result.auto_join ? "generation" : "idle"}>{result.auto_join ? "On" : "Off"}</span></div>
      </section>
      <section className="automation-status-tile" aria-label={`Inverter control: ${control.toLowerCase()}`}>
        <span className="tile-label"><IconPlug aria-hidden="true" size={16} />Inverter control</span>
        <div><span className="state-pill" data-status={control === "Live" ? "generation" : "idle"}>{control}</span></div>
      </section>
      <section className="automation-status-tile" aria-label={`Money protection: ${protection.toLowerCase()}`}>
        <span className="tile-label"><IconShieldCheck aria-hidden="true" size={16} />Money protection</span>
        <div><span className="state-pill" data-status={protectionStatus}>{protection}</span>
          {admin && canWrite && breaker.tripped && <Button size="compact-xs" variant="subtle" color="red" onClick={onResetBreaker}>Reset breaker</Button>}</div>
      </section>
      {octopus && <section className="automation-status-tile" aria-label={`Happy Hour credits: ${result.credits ? `${result.credits.token_balance} ${result.credits.token_balance === 1 ? "token" : "tokens"}` : "unavailable"}`}>
        <span className="tile-label"><IconTicket aria-hidden="true" size={16} />Happy Hour credits</span>
        <div><strong className="credit-number">{result.credits?.token_balance ?? "—"}</strong>{" "}
          <span>{result.credits ? `${result.credits.token_balance === 1 ? "token" : "tokens"}` : "Unavailable"}</span>
          {result.credits && <small className="muted">updated {time(result.credits.updated_at_ms)}</small>}</div>
      </section>}
    </div>
    {octopus && canWrite && siteId && <a className="octopus-change-link" href={`/?site=${encodeURIComponent(siteId)}&tab=octopus`}>Change in Octopus tab</a>}
  </>;
}
