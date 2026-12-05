import { useState } from "react";
import { Button, Select, Text, TextInput } from "@mantine/core";
import { adminApi, type VppSettings } from "../adminApi";
import { blankVpp, validateVpp } from "./state";
import { Confirm, Editor, Secret, useSave } from "./ui";
export function VppEditor({ id, name, settings, close, refresh }: { id: string; name: string; settings: VppSettings | null; close: () => void; refresh: () => Promise<void> }) {
  const [value, setValue] = useState(settings ?? blankVpp()), [enabled, setEnabled] = useState(!!settings), [revision, setRevision] = useState(0), [confirm, setConfirm] = useState(false);
  const state = useSave(), removal = useSave();
  const change = (key: keyof VppSettings, v: string | number | boolean) => setValue({ ...value, [key]: v });
  const number = (key: "charge_power_w" | "discharge_power_w" | "min_soc_pct" | "max_soc_pct", label: string) => <TextInput type="number" step="1" label={label} value={value[key]} onChange={e => change(key, Number(e.currentTarget.value))} />;
  return <><Editor title={`FoxESS Cloud + Axle VPP — ${name}`} pages={[
    { label: "Cloud credentials", content: <><TextInput label="FoxESS device serial" value={value.foxess_device_sn} onChange={e => change("foxess_device_sn", e.currentTarget.value)} /><Secret key={`fox-${revision}`} label="FoxESS API key ref" value={value.foxess_api_key} onChange={v => change("foxess_api_key", v)} /><Secret key={`axle-${revision}`} label="Axle API key ref" value={value.axle_api_key} onChange={v => change("axle_api_key", v)} /><Text size="xs">Each plant has its own Axle key. Keys accept environment references only, e.g. {"${AXLE_API_KEY}"}.</Text></> },
    { label: "Power and SOC limits", content: <>{number("charge_power_w", "Charge limit (W)")}{number("discharge_power_w", "Discharge limit (W)")}<div className="admin-pair">{number("min_soc_pct", "Minimum SOC (%)")}{number("max_soc_pct", "Maximum SOC (%)")}</div><Select label="After event used once" allowDeselect={false} value={value.remove_event_after_use ? "yes" : "no"} onChange={v => change("remove_event_after_use", v === "yes")} data={[{ value: "yes", label: "remove matching final schedule entry" }, { value: "no", label: "leave schedule unchanged" }]} /></> }
  ]} close={close} {...state} saveLabel="Save VPP settings" extra={enabled && <Button color="red" variant="subtle" onClick={() => setConfirm(true)}>Disable VPP</Button>}
    save={() => void state.run(async () => { const error = validateVpp(value); if (error) throw new Error(error); await adminApi.saveVpp(id, value);
      const back = await adminApi.vpp(id); setValue(back ?? blankVpp()); setEnabled(!!back); setRevision(revision + 1); await refresh(); })} />
    {confirm && <Confirm text={`Disable FoxESS Cloud and Axle VPP for "${name}"?`} token={name} close={() => setConfirm(false)} busy={removal.saving} error={removal.error} confirm={() => void removal.run(async () => { await adminApi.saveVpp(id, null); await adminApi.vpp(id); await refresh(); close(); })} />}</>;
}
