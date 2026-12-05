import { useState } from "react";
import { Text, TextInput } from "@mantine/core";
import { adminApi, type AdminPlant } from "../adminApi";
import { Editor, useSave } from "./ui";
export function PlantEditor({ plant, close, refresh }: { plant?: AdminPlant; close: () => void; refresh: () => Promise<void> }) {
  const [id, setId] = useState(plant?.id ?? ""), [name, setName] = useState(plant?.name ?? "");
  const [meta, setMeta] = useState({ country: plant?.country ?? "", city: plant?.city ?? "", commissioned: plant?.commissioned ?? "", system_size_kwp: plant?.system_size_kwp ?? 0 });
  const state = useSave();
  const field = (key: "country" | "city" | "commissioned", label: string) => <TextInput label={label} value={meta[key]} onChange={e => setMeta({ ...meta, [key]: e.currentTarget.value })} />;
  return <Editor title={plant ? `Edit ${plant.name} (${plant.id})` : "Add plant"} close={close} {...state} saveLabel={plant ? "Save plant" : "Create"}
    pages={[{ label: "Plant identity", content: <>{!plant && <TextInput label="ID" value={id} onChange={e => setId(e.currentTarget.value)} />}<TextInput label="Name" value={name} onChange={e => setName(e.currentTarget.value)} />{field("country", "Country")}{field("city", "City")}</> },
      { label: "Plant metadata", content: <>{field("commissioned", "Commissioned")}<TextInput label="Size kWp" type="number" step="0.1" value={meta.system_size_kwp} onChange={e => setMeta({ ...meta, system_size_kwp: parseFloat(e.currentTarget.value) || 0 })} />{plant && <Text size="sm">Inverters: {plant.inverter_count}</Text>}</> }]}
    save={() => void state.run(async () => {
      if (!plant && (!id.trim() || !name.trim())) throw new Error("ID and Name are required");
      const body = { name: name.trim(), meta: { ...meta, country: meta.country.trim(), city: meta.city.trim(), commissioned: meta.commissioned.trim() } };
      if (plant) await adminApi.updatePlant(plant.id, body); else await adminApi.createPlant({ id: id.trim(), ...body });
      await refresh(); close();
    })} />;
}
