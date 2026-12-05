import { useEffect, useRef, useState } from "react";
import { Button, Loader, Switch } from "@mantine/core";
import { api } from "../api";
import { useStore } from "../store";
import { siteDateTimeFormat } from "../timezone";
import { getOctopusIntegration, putOctopusSettings, putOctopusKey, deleteOctopusKey,
  setupOctopus, disconnectOctopus, type OctopusIntegration as Integration, type OctopusSaved } from "../octopusIntegration";
import { putOctopusPolicy, type OctopusPolicy } from "../octopusPolicy";
import { Sheet } from "./ui/Sheet";

type Editor = "key" | "connect" | "account_number" | "supply_point" | "disconnect" | null;
export default function OctopusIntegration({ siteId }: { siteId: string }) {
  const siteName = useStore((s) => s.sites.find((site) => site.id === siteId)?.name ?? siteId);
  const [data, setData] = useState<Integration | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [editor, setEditor] = useState<Editor>(null);
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const keyInput = useRef<HTMLInputElement>(null);
  const accountInput = useRef<HTMLInputElement>(null);
  const mpanInput = useRef<HTMLInputElement>(null);
  const valueInput = useRef<HTMLInputElement>(null);
  useEffect(() => {
    let active = true;
    const poll = () => getOctopusIntegration(siteId).then((fresh) => { if (active) setData(fresh); })
      .catch(() => { if (active) setError("Octopus status is temporarily unavailable."); });
    void poll(); const timer = window.setInterval(() => void poll(), 30000);
    return () => { active = false; window.clearInterval(timer); };
  }, [siteId]);
  function close() {
    if (pending.current) return;
    if (keyInput.current) keyInput.current.value = "";
    setEditor(null); setError(null);
  }
  function open(next: Editor) { setError(null); setNotice(null); setEditor(next); }
  async function write(action: () => Promise<OctopusSaved | OctopusPolicy>) {
    if (!data?.can_edit || pending.current) return;
    pending.current = true; setBusy(true); setError(null); setNotice(null);
    try {
      const result = await action();
      // Always display authoritative state, including the events used by Automation.
      const [fresh] = await Promise.all([getOctopusIntegration(siteId), api.octopusEvents(siteId)]);
      setData(fresh);
      if ("restart_required" in result && result.restart_required) setNotice("Saved — takes effect after the backend restarts");
      else setNotice("Saved");
      setEditor(null);
    } catch (failure) { setError(failure instanceof Error ? failure.message : "Could not save Octopus integration."); }
    finally { pending.current = false; setBusy(false); }
  }
  function policy(field: keyof OctopusPolicy) {
    if (!data?.can_edit || pending.current) return;
    const next = { auto_join: data.auto_join, dry_run: data.dry_run, [field]: !data[field] };
    const message = field === "auto_join" ? next.auto_join
      ? `Octopus events will be joined automatically for ${siteName}.`
      : `Stop automatically joining Octopus events for ${siteName}?`
      : !next.dry_run ? `The automation will write charge schedules to the ${siteName} inverter.`
        : `Switch ${siteName} inverter control to dry run? New automation schedules will not be written.`;
    if (window.confirm(message)) void write(() => putOctopusPolicy(siteId, next));
  }
  function submit(event: React.FormEvent) {
    event.preventDefault();
    if (pending.current) return;
    if (editor === "key" || editor === "connect") {
      const api_key = keyInput.current?.value ?? "";
      // The DOM is the only key storage. Clear it before starting any request.
      if (keyInput.current) keyInput.current.value = "";
      const account_number = accountInput.current?.value ?? "";
      const supply_point = mpanInput.current?.value ?? "";
      if (editor === "connect") void write(() => setupOctopus(siteId, { api_key, account_number, supply_point }));
      else void write(() => putOctopusKey(siteId, api_key));
    } else if (editor === "disconnect") {
      if (valueInput.current?.value === siteName) void write(() => disconnectOctopus(siteId));
      else setError("Type the site name exactly to disconnect.");
    } else if (editor && valueInput.current) {
      const value = valueInput.current.value;
      void write(() => putOctopusSettings(siteId, { [editor]: value }));
    }
  }
  const time = (stamp: number | null) => stamp == null ? "unknown" : siteDateTimeFormat("en-GB", {
    timeZone: data?.timezone ?? "Europe/London", hour: "2-digit", minute: "2-digit", hourCycle: "h23",
  }).format(stamp);
  if (!data) return <div role="status">{error ?? "Loading Octopus integration…"}</div>;
  const connection = data.health.last_error ? `${data.health.last_error} · ${time(data.health.last_error_ms)}`
    : data.health.last_ok_ms == null ? "Awaiting first poll" : `OK · last ok ${time(data.health.last_ok_ms)}`;
  const keyLabel = { store: "Saved in app", environment: "From server", missing: "Missing" }[data.api_key];
  const tile = (label: string, value: string, status?: string) => <section className="automation-status-tile" aria-label={`${label}: ${value}`}>
    <span className="tile-label">{label}</span><div data-status={status}>{value}</div>
  </section>;
  const editingIdentifier = editor === "account_number" || editor === "supply_point";
  const editorForm = <form className="octopus-editor" onSubmit={submit}>
        {editor === "connect" && <p>Connect {siteName} with dry run enabled and auto-booking off. You can enable live control later.</p>}
        {(editor === "key" || editor === "connect") && <label>Octopus API key<input ref={keyInput} type="password" autoComplete="off" name="octopus-key" required disabled={busy} /></label>}
        {editor === "connect" && <>
          <label>Account number<input ref={accountInput} required pattern="A-[0-9A-F]{8}" placeholder="A-XXXXXXXX" disabled={busy} /></label>
          <label>MPAN<input ref={mpanInput} required pattern="[0-9]{13}" inputMode="numeric" disabled={busy} /></label>
        </>}
        {(editor === "account_number" || editor === "supply_point") && <label>{editor === "account_number" ? "Account number" : "MPAN"}
          <input key={editor} ref={valueInput} required pattern={editor === "account_number" ? "A-[0-9A-F]{8}" : "[0-9]{13}"}
            defaultValue={data[editor] === "from server environment" ? "" : data[editor] ?? ""} disabled={busy} />
        </label>}
        {editor === "disconnect" && <label>Type {siteName} to disconnect<input ref={valueInput} required disabled={busy} autoComplete="off" /></label>}
        {error && <p role="alert">{error}</p>}
        <div className="octopus-actions"><Button type="submit" disabled={busy}>{busy ? "Validating…" : editor === "key" || editor === "connect" ? "Validate & save" : editor === "disconnect" ? "Disconnect Octopus" : "Save"}</Button>
          <Button variant="subtle" disabled={busy} onClick={close}>Cancel</Button></div>
        {busy && <Loader size="sm" aria-label="Validating key" />}
      </form>;
  return <div className="octopus-integration">
    <h2>Octopus</h2>
    {!data.configured ? <p>Octopus not connected</p> : <>
      <div className="octopus-status-grid">
        {tile("Connection", connection, data.health.last_error ? "fault" : data.health.last_ok_ms ? "generation" : "idle")}
        {tile("API key", keyLabel)}{tile("Account", data.account_number ?? "—")}{tile("MPAN", data.supply_point ?? "—")}
        {tile("Polling", `Every ${data.poll_ms_effective / 60000} min · next ${time(data.health.next_poll_ms)}`)}
        {tile("Happy Hour credits", data.credits ? `${data.credits.token_balance} ${data.credits.token_balance === 1 ? "token" : "tokens"}` : "Unavailable")}
      </div>
      {!editingIdentifier && <section className="octopus-settings" aria-label="Octopus settings">
        {data.can_edit ? <>
          <Switch label="Auto-booking" aria-label="Octopus auto-booking" checked={data.auto_join} disabled={busy} onChange={() => policy("auto_join")} />
          <Switch label="Live inverter control" aria-label="Live inverter control" checked={!data.dry_run} disabled={busy} onChange={() => policy("dry_run")} />
          <Switch label="Include test events" checked={data.include_dev_events} disabled={busy}
            onChange={() => void write(() => putOctopusSettings(siteId, { include_dev_events: !data.include_dev_events }))} />
          <label className="octopus-poll">Polling interval<select aria-label="Polling interval" disabled={busy} value={data.poll_ms_effective}
            onChange={(e) => { const poll_ms = Number(e.currentTarget.value); void write(() => putOctopusSettings(siteId, { poll_ms })); }}>
            {![900000,1800000,3600000].includes(data.poll_ms_effective) && <option value={data.poll_ms_effective}>{data.poll_ms_effective / 60000} minutes</option>}
            {[15,30,60].map((min) => <option key={min} value={min * 60000}>{min} minutes</option>)}
          </select></label>
        </> : <p>Auto-booking {data.auto_join ? "on" : "off"} · Inverter control {data.dry_run ? "dry run" : "live"} · Test events {data.include_dev_events ? "included" : "excluded"}</p>}
      </section>}
    </>}
    {data.can_edit && !editingIdentifier && <div className="octopus-actions">
      {!data.configured ? <Button onClick={() => open("connect")}>Connect Octopus</Button> : <>
        <Button variant="light" disabled={busy} onClick={() => open("account_number")}>Edit account</Button>
        <Button variant="light" disabled={busy} onClick={() => open("supply_point")}>Edit MPAN</Button>
        <Button disabled={busy} onClick={() => open("key")}>{data.api_key === "missing" ? "Add key" : "Replace key"}</Button>
        {data.api_key === "store" && <Button variant="light" disabled={busy} onClick={() => {
          if (window.confirm(`Use the server key for ${siteName}? The key saved in the app will be removed.`)) void write(() => deleteOctopusKey(siteId));
        }}>Use server key</Button>}
        <Button color="red" variant="subtle" disabled={busy} onClick={() => open("disconnect")}>Disconnect</Button>
      </>}
    </div>}
    {busy && <Loader size="sm" aria-label="Saving Octopus" />}
    {error && !editor && <p role="alert">{error}</p>}{notice && <p role="status">{notice}</p>}
    <small className="muted">Times: {data.timezone}</small>
    {data.can_edit && (editor === "account_number" || editor === "supply_point") && <section className="octopus-inline" aria-label="Edit account settings">{editorForm}</section>}
    {data.can_edit && editor !== "account_number" && editor !== "supply_point" && <Sheet opened={editor !== null} onClose={close} title={editor === "connect" ? "Connect Octopus" : editor === "disconnect" ? "Disconnect Octopus" : editor === "key" ? "Octopus API key" : "Octopus account settings"}>
      {editorForm}

    </Sheet>}
  </div>;
}
