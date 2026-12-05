import { useState } from "react";
import { Button, Select, Text, TextInput } from "@mantine/core";
import { adminApi, type ModelMap, type Register, type Topic } from "../adminApi";
import { Editor, useSave } from "./ui";
export function ModelEditor({ name: initialName, model, close, refresh }: { name?: string; model?: ModelMap; close: () => void; refresh: () => Promise<void> }) {
  const [name, setName] = useState(initialName ?? ""), [registers, setRegisters] = useState<Register[]>(structuredClone(model?.registers ?? [])), [topics, setTopics] = useState<Topic[]>(structuredClone(model?.topics ?? []));
  const state = useSave();
  const pages = [{ label: "Model", content: <><TextInput label="Model name" disabled={!!initialName} value={name} onChange={e => setName(e.currentTarget.value)} /><Text size="sm">Decoder maps. Inverters using this model reload after saving.</Text>
    <Button variant="default" onClick={() => setRegisters([...registers, { field: "", address: 0, kind: "u16", scale: 1 }])}>Add register</Button>
    <Button variant="default" onClick={() => setTopics([...topics, { field: "", topic: "", scale: 1 }])}>Add topic</Button><Text size="sm">{registers.length} registers · {topics.length} topics. Use Next fields to edit each map.</Text></> },
    ...registers.map((r, i) => {
      const change = (patch: Partial<Register>) => setRegisters(registers.map((old, n) => n === i ? { ...old, ...patch } : old));
      return { label: `Modbus register ${i + 1}`, content: <><TextInput label="Field" value={r.field} onChange={e => change({ field: e.currentTarget.value })} /><div className="admin-pair"><TextInput label="Address" type="number" value={r.address} onChange={e => change({ address: +e.currentTarget.value })} /><Select label="Kind" allowDeselect={false} data={["u16", "i16", "u32", "i32"]} value={r.kind} onChange={kind => change({ kind: kind as Register["kind"] })} /></div><TextInput label="Scale" type="number" step="any" value={r.scale} onChange={e => change({ scale: +e.currentTarget.value })} /><Button variant="subtle" color="red" onClick={() => setRegisters(registers.filter((_, n) => n !== i))}>Remove register</Button></> };
    }),
    ...topics.map((t, i) => {
      const change = (patch: Partial<Topic>) => setTopics(topics.map((old, n) => { const next = { ...old, ...patch }; if (!next.pointer) delete next.pointer; return n === i ? next : old; }));
      return { label: `MQTT topic ${i + 1}`, content: <><TextInput label="Field" value={t.field} onChange={e => change({ field: e.currentTarget.value })} /><TextInput label="Topic" value={t.topic} onChange={e => change({ topic: e.currentTarget.value })} /><div className="admin-pair"><TextInput label="Scale" type="number" step="any" value={t.scale} onChange={e => change({ scale: +e.currentTarget.value })} /><TextInput label="JSON pointer" value={t.pointer ?? ""} placeholder="/bms/soc" onChange={e => change({ pointer: e.currentTarget.value })} /></div><Button variant="subtle" color="red" onClick={() => setTopics(topics.filter((_, n) => n !== i))}>Remove topic</Button></> };
    })];
  return <Editor title={initialName ? `Model ${initialName}` : "Create empty model"} pages={pages} close={close} {...state} saveLabel="Save model" save={() => void state.run(async () => {
    if (!name.trim()) throw new Error("model name required");
    await adminApi.saveModel(name.trim(), { ...(registers.length ? { registers } : {}), ...(topics.length ? { topics } : {}) });
    await refresh(); close();
  })} />;
}
