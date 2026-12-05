import { useState } from "react";
import { Button, Select, Text, TextInput } from "@mantine/core";
import { adminApi, type AlertChannel, type AlertRule, type AlertTrigger } from "../adminApi";
import { validateAlerts } from "./state";
import { Editor, useSave } from "./ui";
const trigger = (type: string): AlertTrigger => type === "soc_low" ? { type, pct: 20 } : type === "offline" ? { type, minutes: 10 } : { type: "fault" };
const channel = (type: string): AlertChannel => type === "whats_app" ? { type, number: "" } : type === "email" ? { type, address: "" } : { type: "webhook", url: "" };
export function AlertsEditor({ id, name, initial, close, refresh }: { id: string; name: string; initial: AlertRule[]; close: () => void; refresh: () => Promise<void> }) {
  const [rules, setRules] = useState(initial);
  const state = useSave();
  const update = (i: number, patch: Partial<AlertRule>) => setRules(rules.map((r, n) => n === i ? { ...r, ...patch } : r));
  const pages = [{ label: "Alert Options", content: <><Text>{rules.length} rules configured. Use Next fields to edit each rule and its delivery channels.</Text><Button variant="default" onClick={() => setRules([...rules, { id: `rule-${Date.now()}`, name: "New rule", enabled: true, trigger: trigger("soc_low"), channels: [] }])}>Add rule</Button></> },
    ...rules.flatMap((r, i) => [{ label: `Rule ${i + 1}`, content: <><TextInput label="Rule name" value={r.name} onChange={e => update(i, { name: e.currentTarget.value })} /><Select label="Trigger" allowDeselect={false} data={[{ value: "soc_low", label: "Battery SOC low (%)" }, { value: "offline", label: "Device offline (min)" }, { value: "fault", label: "Any fault" }]} value={r.trigger.type} onChange={v => update(i, { trigger: trigger(v!) })} />
      <div className="admin-pair">{r.trigger.type !== "fault" && <TextInput label={r.trigger.type === "soc_low" ? "Below %" : "Minutes"} type="number" value={r.trigger.type === "soc_low" ? r.trigger.pct : r.trigger.minutes} onChange={e => update(i, { trigger: r.trigger.type === "soc_low" ? { type: "soc_low", pct: parseFloat(e.currentTarget.value) || 0 } : { type: "offline", minutes: parseFloat(e.currentTarget.value) || 0 } })} />}
      <Select label="Enabled" allowDeselect={false} data={["yes", "no"]} value={r.enabled ? "yes" : "no"} onChange={v => update(i, { enabled: v === "yes" })} /></div><div className="admin-pair"><Button variant="subtle" color="red" onClick={() => setRules(rules.filter((_, n) => n !== i))}>Remove rule</Button><Button variant="default" onClick={() => update(i, { channels: [...r.channels, channel("whats_app")] })}>Add channel</Button></div></> },
      ...r.channels.map((c, ci) => {
        const change = (next: AlertChannel) => update(i, { channels: r.channels.map((old, n) => n === ci ? next : old) });
        return { label: `Rule ${i + 1} · channel ${ci + 1}`, content: <><Select label="Channel" allowDeselect={false} data={[{ value: "whats_app", label: "WhatsApp" }, { value: "email", label: "Email" }, { value: "webhook", label: "Webhook" }]} value={c.type} onChange={v => change(channel(v!))} /><TextInput label={c.type === "whats_app" ? "Number" : c.type === "email" ? "Address" : "URL"} value={c.type === "whats_app" ? c.number : c.type === "email" ? c.address : c.url} onChange={e => change(c.type === "whats_app" ? { ...c, number: e.currentTarget.value } : c.type === "email" ? { ...c, address: e.currentTarget.value } : { ...c, url: e.currentTarget.value })} />
          {c.type === "whats_app" && c.number && !/^\+\d{7,15}$/.test(c.number) && <Text c="var(--text-fault)">not E.164</Text>}<Button color="red" variant="subtle" onClick={() => update(i, { channels: r.channels.filter((_, n) => n !== ci) })}>Remove channel</Button></> };
      })])];
  return <Editor title={`Alert Options — ${name}`} pages={pages} close={close} {...state} saveLabel="Save rules" save={() => void state.run(async () => {
    const error = validateAlerts(rules); if (error) throw new Error(error);
    await adminApi.saveAlerts(id, rules); setRules(await adminApi.alerts(id)); await refresh();
  })} />;
}
