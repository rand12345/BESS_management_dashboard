import { useState } from "react";
import { Select, Text, TextInput } from "@mantine/core";
import { adminApi, type Source } from "../adminApi";
import { sourceBody } from "./state";
import { Editor, Secret, useSave } from "./ui";
export function SourceEditor({ id, source, close, refresh }: { id: string; source: Source; close: () => void; refresh: () => Promise<void> }) {
  const [src, setSrc] = useState(source), [revision, setRevision] = useState(0);
  const state = useSave();
  const change = (key: string, value: string | number) => setSrc({ ...src, [key]: value });
  const text = (key: string, label: string, value: string | number, number = false) => <TextInput label={label} type={number ? "number" : "text"} value={value} onChange={e => change(key, number ? +e.currentTarget.value : e.currentTarget.value)} />;
  const pages = src.type === "foxess_cloud" ? [{ label: "FoxESS Cloud", content: <>{text("device_sn", "Device serial", src.device_sn)}<Secret key={revision} label="FoxESS API key ref" value={src.api_key} onChange={v => change("api_key", v)} />{text("poll_ms", "Poll interval (ms)", src.poll_ms ?? 60000, true)}<Select label="Solar measurement" value={src.pv_source ?? "strings"} data={[{ value: "strings", label: "PV strings" }, { value: "meter2", label: "Meter2 CT (AC-coupled solar)" }]} onChange={v => { if (v) change("pv_source", v); }} /></> }]
    : src.type === "simulated" ? [{ label: "Simulated telemetry", content: <Text size="sm">This source generates telemetry locally.</Text> }]
    : [{ label: src.type === "mqtt" ? "MQTT connection" : "Modbus TCP connection", content: <>{text("host", "Host", src.host)}<div className="admin-pair">{text("port", "Port", src.port, true)}{src.type === "modbus_tcp" && text("unit", "Unit", src.unit, true)}</div>{text("map", "Model map", src.map)}{src.type === "mqtt" && text("base_topic", "Base topic", src.base_topic)}</> },
      ...(src.type === "mqtt" ? [{ label: "Broker credentials", content: <>{text("username", "Username (ref e.g. ${MQTT_USER})", src.username ?? "")}<Secret key={revision} label="Broker password" value={src.password} onChange={v => change("password", v)} /><Text size="sm">Password is never shown. Leave unchanged to keep the stored value; replace with a secret or an environment reference.</Text></> }] : [])];
  return <Editor title={`Source — ${id} (${src.type})`} pages={pages} close={close} {...state} saveLabel="Save source" save={() => void state.run(async () => {
    await adminApi.saveSource(id, sourceBody(src));
    setSrc(await adminApi.source(id)); setRevision(revision + 1); await refresh();
  })} />;
}
